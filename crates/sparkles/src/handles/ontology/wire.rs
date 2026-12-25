//! The JSON forms of the ontology handle's answers, which the HTTP routes, the MCP tool
//! and the Python, Node.js and JVM bindings share, and [`call`], which reads a request
//! in the same form and answers it.
//!
//! A request is a JSON object. `graph` names the graph read, as a string or a list
//! (`"default"` or an IRI), `imports` is a boolean or `"fetch"` on live reads, `mode` is `lenient` or `strict`,
//! `at` names a state as queries do (`commit:N`, a snapshot or a time), and
//! `inferences` reads the materialized inferences with the ontology. The other members
//! depend on the operation and are listed on [`call`]. An axiom is given in its JSON form
//! ([`sparkles_owl::json`]) or as a string in functional-style syntax, with the dataset's
//! prefixes and the standard ones.

use super::browse;
use super::classify::{Classified, ClassifyRequest};
use super::dl_query::{DlAnswers, DlQueryAnswer, DlQueryRequest, DlReasoning};
use super::guards::{GuardAnswer, GuardRequest};
use super::locality::{ModuleAnswer, ModuleRequest, SliceEvaluation};
use super::search;
use super::{
    CheckRequest, EditOutcome, EditRequest, OntologyDiff, OntologyRequest, Opened, ReadView,
    check_opened, parse_axiom_types, parse_profiles, report_view_json,
};
use crate::Dataset;
use crate::error::{Error, Result};
use crate::history::At;
use crate::sparql::QueryOptions;
use serde_json::{Map, Value as J, json};
use sparkles_owl::guards::GuardSeverity;
use sparkles_owl::ofn::Renderer;
use sparkles_owl::profiles::{Profile, Report};
use sparkles_owl::transform::locality::ModuleKind;
use sparkles_owl::{
    Axiom, AxiomKind, AxiomType, ClassExpression, DataRange, Entity, EntityKind, Individual,
    ObjectPropertyExpression, SubObjectPropertyExpression, read,
};
use sparkles_reasoner::inputs::{GraphRef, ImportMode};
use std::collections::BTreeSet;

/// The most axioms one page lists.
pub const MAX_LIMIT: usize = 10_000;
/// The axioms a page lists by default.
pub const DEFAULT_LIMIT: usize = 100;
/// The diagnostics a summary lists.
pub const SUMMARY_DIAGNOSTICS: usize = 100;
/// The axioms each side of a diff lists by default.
pub const DIFF_LIMIT: usize = 1000;

/// A renderer with the dataset's prefixes, for functional-style output.
pub fn renderer(ds: &Dataset) -> Renderer {
    Renderer::new(ds.prefixes())
}

fn header_json(h: &sparkles_owl::Header, r: &Renderer) -> J {
    json!({
        "iri": h.iri.as_ref().map(|i| i.as_str()),
        "versionIri": h.version_iri.as_ref().map(|i| i.as_str()),
        "imports": h.imports.iter().map(|i| i.as_str()).collect::<Vec<_>>(),
        "annotations": h.annotations.iter().map(|a| r.annotation(a)).collect::<Vec<_>>(),
    })
}

/// The members every answer about an open ontology carries: the dataset, the commit,
/// the mode, the graphs read, the imports, the warnings of the read and, for an inferred
/// view, the inferences read.
pub fn opened_json(name: &str, o: &Opened, req: &OntologyRequest) -> J {
    read_json(name, &o.view(), req)
}

/// [`opened_json`] for the read `o` describes.
pub fn read_json(name: &str, o: &ReadView<'_>, req: &OntologyRequest) -> J {
    let mut j = json!({
        "dataset": name,
        "commit": o.commit,
        "mode": req.mode.as_str(),
        "graphs": o.graphs.iter().map(|g| g.as_str()).collect::<Vec<_>>(),
        "imports": o.imports.iter().map(|i| json!({"iri": i.iri, "graph": i.graph})).collect::<Vec<_>>(),
        "warnings": o.warnings,
    });
    if req.inferences {
        j["inferences"] = inference_json(o.inferences, |n| o.graph_name(n));
    }
    j
}

/// The most bytes that [`read_json`] holds at once, found without a copy. `json!` copies the
/// list of the imports, and the other lists are collected before they are written.
fn read_bytes(name: &str, o: &ReadView<'_>, req: &OntologyRequest) -> u64 {
    // a value, its place in the list it is collected from and a short text
    const VALUE: usize = size_of::<J>() + size_of::<&str>() + 64;
    let graphs = o.graphs.iter().map(|g| VALUE + g.as_str().len());
    let imports = o.imports.iter().map(|i| {
        let text = i.iri.len() + i.graph.as_ref().map_or(0, String::len);
        2 * (VALUE + MAP_NODE + text)
    });
    let warnings = o.warnings.iter().map(|w| VALUE + w.len());
    let inferences = o.inferences.filter(|_| req.inferences).map_or(0, |i| {
        o.graph_name(i.graph).len() + i.profile.len() + i.reason.as_ref().map_or(0, String::len)
    });
    let lists = graphs.chain(imports).chain(warnings).sum::<usize>();
    // the object and the one of the inferences, with the members of a fixed size
    (4 * MAP_NODE + 16 * VALUE + name.len() + lists + inferences) as u64
}

fn inference_json<'a>(info: Option<&super::Inferences>, graph: impl Fn(u32) -> &'a str) -> J {
    match info {
        None => json!({ "included": false }),
        Some(i) => json!({
            "included": true,
            "graph": graph(i.graph),
            "profile": i.profile,
            "stale": i.stale,
            "commitsSince": i.commits_since,
            "reason": i.reason,
        }),
    }
}

/// The JSON of the summary of an open ontology, as `GET /$/ontology/{ds}` answers it.
pub fn summary_body(name: &str, o: &Opened, req: &OntologyRequest, r: &Renderer) -> J {
    let s = o.summary();
    let mut j = opened_json(name, o, req);
    j["header"] = header_json(&s.header, r);
    j["axioms"] = json!(
        s.axioms
            .iter()
            .map(|(t, n)| (t.name().to_string(), json!(*n)))
            .collect::<Map<String, J>>()
    );
    j["axiomCount"] = json!(s.axioms.values().sum::<usize>());
    j["entities"] = json!(
        s.entities
            .iter()
            .map(|(k, n)| (k.name().to_string(), json!(*n)))
            .collect::<Map<String, J>>()
    );
    j["triples"] = json!(s.triples);
    j["unmapped"] = json!(s.unmapped);
    j["diagnostics"] = json!({
        "warnings": s.warnings,
        "errors": s.errors,
        "list": o.ontology.diagnostics.iter().take(SUMMARY_DIAGNOSTICS).map(|d| json!({
            "severity": d.severity.as_str(),
            "code": d.code,
            "message": d.message,
        })).collect::<Vec<_>>(),
    });
    j["closure"] = closure_json(&o.closure);
    j["cached"] = json!(o.cached);
    j
}

/// What a summary answers: everything, or the head alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SummaryView {
    Full,
    Head,
    Diagram,
}

/// The view `v` names, `full` when it is absent.
pub fn summary_view(v: Option<&str>) -> Result<SummaryView> {
    match v {
        None | Some("full") => Ok(SummaryView::Full),
        Some("head") => Ok(SummaryView::Head),
        Some("diagram") => Ok(SummaryView::Diagram),
        Some(v) => Err(bad(format!(
            "view must be full, diagram or head, not '{v}'"
        ))),
    }
}

/// The JSON of the head of an open ontology, as `GET /$/ontology/{ds}?view=head`
/// answers it: the members of [`summary_body`] that need no mapping of the whole graph,
/// which are the read's members, `header`, `entities` and `closure`, with `view`.
pub fn head_body(name: &str, h: &super::head::Head, req: &OntologyRequest, r: &Renderer) -> J {
    let mut j = read_json(name, &h.view(), req);
    j["view"] = json!("head");
    j["header"] = header_json(&h.header, r);
    j["entities"] = json!(
        h.entities
            .iter()
            .map(|(k, n)| (k.name().to_string(), json!(*n)))
            .collect::<Map<String, J>>()
    );
    j["closure"] = closure_json(&h.closure);
    j
}

/// The edges of an imports closure as the summary answers them (spec U12, import
/// resolution): the importing graph, the IRI, the graphs it resolved to, the source that
/// resolved it and whether it closes a cycle.
pub fn closure_json(edges: &[super::ImportEdge]) -> J {
    J::Array(
        edges
            .iter()
            .map(|e| {
                json!({
                    "from": e.from.as_str(),
                    "iri": e.iri,
                    "graphs": e.graphs,
                    "via": e.via.map(|v| v.as_str()),
                    "cycle": e.cycle,
                })
            })
            .collect(),
    )
}

/// What a listing of axioms keeps.
#[derive(Clone, Debug)]
pub struct AxiomQuery {
    pub types: Option<BTreeSet<AxiomType>>,
    pub about: Option<String>,
    pub assertions: bool,
    pub limit: usize,
    pub offset: usize,
}

impl Default for AxiomQuery {
    fn default() -> AxiomQuery {
        AxiomQuery {
            types: None,
            about: None,
            assertions: false,
            limit: DEFAULT_LIMIT,
            offset: 0,
        }
    }
}

/// One page of axioms, with the graph each was read from, and the total.
pub struct Page {
    pub items: Vec<(Axiom, Option<u32>)>,
    pub total: usize,
    pub offset: usize,
}

/// The page `q` asks for: the terminology's axioms in order, then the assertions the
/// store holds when `q.assertions` is set.
pub fn axiom_page(o: &Opened, q: &AxiomQuery, opts: &QueryOptions) -> Result<Page> {
    axiom_page_with_poll(o, q, opts, || super::check(opts))
}

fn axiom_page_with_poll(
    o: &Opened,
    q: &AxiomQuery,
    opts: &QueryOptions,
    poll: impl FnMut() -> Result<()>,
) -> Result<Page> {
    scan_axiom_page(o, q, opts, poll, |_| {})
}

/// Collect the same bounded diagnostics as a local working ontology while
/// scanning the assertions for the page. No second assertion walk is needed.
pub fn axiom_page_with_unmapped(
    o: &Opened,
    q: &AxiomQuery,
    opts: &QueryOptions,
) -> Result<(Page, sparkles_owl::classify::Unmapped)> {
    let mut unread = sparkles_owl::classify::Unmapped::default();
    let page = scan_axiom_page(o, q, opts, || super::check(opts), |t| unread.push(t))?;
    let unmapped = super::classify::unmapped_of(&o.ontology, &unread, &Default::default());
    Ok((page, unmapped))
}

fn scan_axiom_page(
    o: &Opened,
    q: &AxiomQuery,
    opts: &QueryOptions,
    mut poll: impl FnMut() -> Result<()>,
    mut unread: impl FnMut(&oxrdf::Triple),
) -> Result<Page> {
    let keep = |ax: &Axiom| {
        q.types
            .as_ref()
            .is_none_or(|t| t.contains(&ax.axiom_type()))
            && q.about.as_deref().is_none_or(|a| ax.mentions(a))
    };
    let mut items: Vec<(Axiom, Option<u32>)> = Vec::new();
    let mut total = 0usize;
    for (idx, (ax, origins)) in o.ontology.axioms.iter().enumerate() {
        if idx & 255 == 0 {
            poll()?;
        }
        if keep(ax) {
            if total >= q.offset && items.len() < q.limit {
                items.push((ax.clone(), origins.first().map(|x| x.graph)));
            }
            total += 1;
        }
    }
    let wants_assertions = q
        .types
        .as_ref()
        .is_none_or(|t| t.iter().any(|t| t.is_assertion()));
    if q.assertions && wants_assertions {
        o.assertions(opts, |ax, triple, g| {
            let Some(ax) = ax else {
                unread(triple);
                return Ok(true);
            };
            if keep(&ax) {
                if total >= q.offset && items.len() < q.limit {
                    items.push((ax, Some(g)));
                }
                total += 1;
            }
            Ok(true)
        })?;
    }
    Ok(Page {
        items,
        total,
        offset: q.offset,
    })
}

/// The JSON of one axiom of a listing or a diff: its type, its functional-style form,
/// its JSON form and the graph it is in.
pub fn axiom_json(ax: &Axiom, graph: Option<&str>, r: &Renderer) -> J {
    let mut j = json!({
        "type": ax.axiom_type().name(),
        "ofn": r.axiom(ax),
        "axiom": sparkles_owl::json::axiom(ax),
    });
    if let Some(g) = graph {
        j["graph"] = g.into();
    }
    j
}

/// Like [`axiom_json`], returning `None` before materializing OFN or JSON trees if the
/// rendered axiom cannot fit within `max_bytes`.
pub fn axiom_json_bounded(
    ax: &Axiom,
    graph: Option<&str>,
    r: &Renderer,
    max_bytes: usize,
) -> Option<J> {
    if !sparkles_owl::json::axiom_fits_bytes(ax, max_bytes) {
        return None;
    }
    let ofn = r.axiom_bounded(ax, max_bytes)?;
    let mut j = json!({
        "type": ax.axiom_type().name(),
        "ofn": ofn,
        "axiom": sparkles_owl::json::axiom(ax),
    });
    if let Some(g) = graph {
        j["graph"] = g.into();
    }
    Some(j)
}

/// The JSON of a page of axioms.
pub fn page_body(name: &str, o: &Opened, req: &OntologyRequest, r: &Renderer, page: &Page) -> J {
    let next = page.offset + page.items.len();
    let list: Vec<J> = page
        .items
        .iter()
        .map(|(ax, g)| axiom_json(ax, g.map(|g| o.graph_name(g)), r))
        .collect();
    let mut j = opened_json(name, o, req);
    j["axioms"] = J::Array(list);
    j["total"] = json!(page.total);
    j["offset"] = json!(page.offset);
    j["next"] = if next < page.total {
        json!(next)
    } else {
        J::Null
    };
    j
}

/// The JSON of the reports of a check.
pub fn check_body(
    name: &str,
    o: &Opened,
    req: &OntologyRequest,
    r: &Renderer,
    reports: &[Report],
    assertions: bool,
) -> J {
    reports_body(name, &o.view(), req, r, reports, assertions)
}

/// [`check_body`] for the read `o` describes.
pub fn reports_body(
    name: &str,
    o: &ReadView<'_>,
    req: &OntologyRequest,
    r: &Renderer,
    reports: &[Report],
    assertions: bool,
) -> J {
    let mut j = read_json(name, o, req);
    j["conforms"] = json!(reports.iter().all(|r| r.conforms));
    j["assertions"] = json!(assertions);
    j["reports"] = J::Array(reports.iter().map(|x| report_view_json(o, x, r)).collect());
    j
}

/// The JSON of what an edit did. `addedAxioms` and `removedAxioms` list the axioms the
/// edit wrote and removed, at most [`MAX_LIMIT`] of each, so that a client can undo the
/// edit exactly; `axiomsTruncated` says whether a list was cut.
pub fn edit_body(e: &EditOutcome, r: &Renderer) -> J {
    edit_body_bounded(e, r, usize::MAX)
}

/// Serialized byte length of the empty-array scalar envelope of [`edit_body_bounded`].
pub fn edit_body_shell_bytes(e: &EditOutcome) -> usize {
    let shell = json!({
        "added": e.added,
        "present": e.present,
        "removed": e.removed,
        "absent": [],
        "declared": [],
        "addedAxioms": [],
        "removedAxioms": [],
        "axiomsTruncated": false,
        "inserted": e.inserted,
        "deleted": e.deleted,
        "kept": e.kept,
        "committed": e.receipt.committed,
    });
    serde_json::to_string(&shell).map_or(256, |s| s.len())
}

/// Like [`edit_body`], additionally capping the serialized JSON byte footprint of the
/// entire body (shell plus `absent`, `declared`, `addedAxioms`, and `removedAxioms`) at
/// `max_bytes` (including the first rendered entry), stopping before rendering oversized
/// entries and marking `axiomsTruncated` when any entry is omitted.
pub fn edit_body_bounded(e: &EditOutcome, r: &Renderer, max_bytes: usize) -> J {
    let mut used = edit_body_shell_bytes(e);
    let mut truncated = e.added_axioms.len() > MAX_LIMIT || e.removed_axioms.len() > MAX_LIMIT;

    let mut absent = Vec::new();
    for a in &e.absent {
        let rem = max_bytes.saturating_sub(used.saturating_add(3));
        if rem == 0 {
            truncated = true;
            break;
        }
        let Some(s) = r.axiom_bounded(a, rem) else {
            truncated = true;
            break;
        };
        let entry_bytes = serde_json::to_string(&s)
            .map_or(usize::MAX, |j| j.len())
            .saturating_add(1);
        if used.saturating_add(entry_bytes) > max_bytes {
            truncated = true;
            break;
        }
        used = used.saturating_add(entry_bytes);
        absent.push(s);
    }

    let mut declared = Vec::new();
    for d in &e.declared {
        let rem = max_bytes.saturating_sub(used.saturating_add(3));
        if rem == 0 {
            truncated = true;
            break;
        }
        let Some(s) = r.entity_bounded(d, rem) else {
            truncated = true;
            break;
        };
        let entry_bytes = serde_json::to_string(&s)
            .map_or(usize::MAX, |j| j.len())
            .saturating_add(1);
        if used.saturating_add(entry_bytes) > max_bytes {
            truncated = true;
            break;
        }
        used = used.saturating_add(entry_bytes);
        declared.push(s);
    }

    let mut list_bounded = |l: &[Axiom]| -> Vec<J> {
        let mut out = Vec::new();
        for a in l.iter().take(MAX_LIMIT) {
            let rem = max_bytes.saturating_sub(used.saturating_add(1));
            if rem == 0 {
                truncated = true;
                break;
            }
            let Some(j) = axiom_json_bounded(a, None, r, rem) else {
                truncated = true;
                break;
            };
            let entry_bytes = serde_json::to_string(&j)
                .map_or(usize::MAX, |s| s.len())
                .saturating_add(1);
            if used.saturating_add(entry_bytes) > max_bytes {
                truncated = true;
                break;
            }
            used = used.saturating_add(entry_bytes);
            out.push(j);
        }
        out
    };

    let added_axioms = list_bounded(&e.added_axioms);
    let removed_axioms = list_bounded(&e.removed_axioms);

    json!({
        "added": e.added,
        "present": e.present,
        "removed": e.removed,
        "absent": absent,
        "declared": declared,
        "addedAxioms": added_axioms,
        "removedAxioms": removed_axioms,
        "axiomsTruncated": truncated,
        "inserted": e.inserted,
        "deleted": e.deleted,
        "kept": e.kept,
        "committed": e.receipt.committed,
    })
}

/// Whether the ontology's terminology declares or uses `iri`.
pub fn mentioned(o: &Opened, iri: &str) -> bool {
    o.ontology.axiom_set().any(|a| a.mentions(iri))
}

/// The JSON of an ontology diff, with at most `limit` axioms on each side.
pub fn diff_body(
    name: &str,
    d: &OntologyDiff,
    req: &OntologyRequest,
    assertions: bool,
    limit: usize,
    r: &Renderer,
) -> J {
    let side = |v: &[super::AxiomChange]| -> J {
        J::Array(
            v.iter()
                .take(limit)
                .map(|c| axiom_json(&c.axiom, Some(&c.graph), r))
                .collect(),
        )
    };
    json!({
        "dataset": name,
        "from": d.from,
        "to": d.to,
        "graphs": req.graphs.iter().map(|g| g.as_str()).collect::<Vec<_>>(),
        "mode": req.mode.as_str(),
        "assertions": assertions,
        "added": side(&d.added),
        "removed": side(&d.removed),
        "addedCount": d.added.len(),
        "removedCount": d.removed.len(),
        "truncated": d.added.len() > limit || d.removed.len() > limit,
        "changedQuads": d.changed_quads,
        "method": d.method.as_str(),
    })
}

/// The diff as lines: `+ axiom` for each added axiom, then `- axiom` for each removed
/// one, in functional-style syntax with the dataset's prefixes.
pub fn diff_lines(d: &OntologyDiff, limit: usize, r: &Renderer) -> String {
    let mut s = String::new();
    for c in d.added.iter().take(limit) {
        s.push_str("+ ");
        s.push_str(&r.axiom(&c.axiom));
        s.push('\n');
    }
    for c in d.removed.iter().take(limit) {
        s.push_str("- ");
        s.push_str(&r.axiom(&c.axiom));
        s.push('\n');
    }
    s
}

// ------------------------------------------------------------- entities ------

/// Collect and sort the entities of `kinds` (every kind when `None`), polling `opts`
/// for cancellation and deadline expiration throughout scanning and ordering.
pub fn entities_sorted(
    o: &Opened,
    kinds: Option<&BTreeSet<EntityKind>>,
    opts: &QueryOptions,
) -> Result<Vec<Entity>> {
    super::check(opts)?;
    let mut ordered: BTreeSet<(sparkles_owl::Iri, EntityKind)> = BTreeSet::new();
    let lenient = o.ontology.mode == sparkles_owl::Mode::Lenient;
    let sources = o
        .ontology
        .typing
        .declared
        .iter()
        .chain(o.ontology.typing.inferred.iter().filter(|_| lenient));
    for (idx, (iri, mask)) in sources.enumerate() {
        if idx & 255 == 0 {
            super::check(opts)?;
        }
        for k in EntityKind::ALL {
            if mask.has(k) && kinds.is_none_or(|ks| ks.contains(&k)) {
                ordered.insert((sparkles_owl::iri(iri.as_str()), k));
            }
        }
    }
    super::check(opts)?;
    let mut all = Vec::with_capacity(ordered.len());
    for (idx, (iri, k)) in ordered.into_iter().enumerate() {
        if idx & 255 == 0 {
            super::check(opts)?;
        }
        all.push(Entity::of_kind(k, iri));
    }
    super::check(opts)?;
    Ok(all)
}

/// The entities of the kinds `kinds` (every kind when `None`), one page at a time.
pub fn entities_body(
    name: &str,
    o: &Opened,
    req: &OntologyRequest,
    kinds: Option<&BTreeSet<EntityKind>>,
    limit: usize,
    offset: usize,
) -> J {
    let all = entities_sorted(o, kinds, &QueryOptions::default()).unwrap_or_default();
    let total = all.len();
    let list: Vec<J> = all
        .iter()
        .skip(offset)
        .take(limit)
        .map(|e| json!({ "kind": e.kind().name(), "iri": e.iri().as_str() }))
        .collect();
    let next = offset + list.len();
    let mut j = opened_json(name, o, req);
    j["entities"] = J::Array(list);
    j["total"] = json!(total);
    j["offset"] = json!(offset);
    j["next"] = if next < total { json!(next) } else { J::Null };
    j
}

/// Parse a comma-separated list of entity kinds, such as `Class,ObjectProperty`.
pub fn parse_entity_kinds(s: &str) -> Result<BTreeSet<EntityKind>> {
    s.split(',')
        .map(str::trim)
        .filter(|k| !k.is_empty())
        .map(|k| {
            EntityKind::parse(k).ok_or_else(|| {
                bad(format!(
                    "unknown entity kind '{k}': {}",
                    EntityKind::ALL.map(|k| k.name()).join(", ")
                ))
            })
        })
        .collect()
}

/// What an entity answer reads besides the terminology.
#[derive(Clone, Debug)]
pub struct EntityQuery {
    pub iri: String,
    /// the one kind answered (every kind the IRI has when `None`)
    pub kind: Option<EntityKind>,
    /// also stream the assertions the store holds: the instances of a class, and the
    /// types and property assertions of an individual
    pub assertions: bool,
    /// the most entries each streamed list holds
    pub limit: usize,
}

fn ce_json(c: &ClassExpression, r: &Renderer) -> J {
    json!({ "ofn": r.class_expression(c), "expression": sparkles_owl::json::class_expression(c) })
}

fn ope_json(p: &ObjectPropertyExpression, r: &Renderer) -> J {
    json!({ "ofn": r.ope(p), "expression": sparkles_owl::json::ope(p) })
}

fn dr_json(d: &DataRange, r: &Renderer) -> J {
    json!({ "ofn": r.data_range(d), "expression": sparkles_owl::json::data_range(d) })
}

fn individual_json(i: &Individual, r: &Renderer) -> J {
    json!({ "ofn": r.individual(i), "expression": sparkles_owl::json::individual(i) })
}

fn sub_ope_json(p: &SubObjectPropertyExpression, r: &Renderer) -> J {
    match p {
        SubObjectPropertyExpression::Expression(p) => ope_json(p, r),
        SubObjectPropertyExpression::Chain(ps) => json!({
            "ofn": format!(
                "ObjectPropertyChain({})",
                ps.iter().map(|p| r.ope(p)).collect::<Vec<_>>().join(" ")
            ),
            "expression": { "chain": ps.iter().map(sparkles_owl::json::ope).collect::<Vec<_>>() },
        }),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EntityBodyPhase {
    AnnotationsScan,
    StructuralScan,
    OperandScan,
    AssertionPrepass,
    Render,
}

fn iters_eq_polled<'a, T: PartialEq + 'a>(
    a: impl ExactSizeIterator<Item = &'a T>,
    b: impl ExactSizeIterator<Item = &'a T>,
    poll: &mut impl FnMut(EntityBodyPhase) -> Result<()>,
) -> Result<bool> {
    if a.len() != b.len() {
        return Ok(false);
    }
    for (i, (x, y)) in a.zip(b).enumerate() {
        if i & 255 == 0 {
            poll(EntityBodyPhase::OperandScan)?;
        }
        if x != y {
            return Ok(false);
        }
    }
    Ok(true)
}

fn extend_other_operands<T: Clone + Ord>(
    out: &mut BTreeSet<T>,
    xs: &sparkles_owl::Multiset<T>,
    x: &T,
    poll: &mut impl FnMut(EntityBodyPhase) -> Result<()>,
) -> Result<()> {
    if !xs.contains(x) {
        return Ok(());
    }
    let mut skipped = false;
    for (i, e) in xs.iter().enumerate() {
        if i & 255 == 0 {
            poll(EntityBodyPhase::OperandScan)?;
        }
        if !skipped && e == x {
            skipped = true;
        } else {
            out.insert(e.clone());
        }
    }
    Ok(())
}

fn extend_other_set<T: Clone + Ord>(
    out: &mut BTreeSet<T>,
    xs: &BTreeSet<T>,
    x: &T,
    poll: &mut impl FnMut(EntityBodyPhase) -> Result<()>,
) -> Result<()> {
    if !xs.contains(x) {
        return Ok(());
    }
    for (i, e) in xs.iter().enumerate() {
        if i & 255 == 0 {
            poll(EntityBodyPhase::OperandScan)?;
        }
        if e != x {
            out.insert(e.clone());
        }
    }
    Ok(())
}

fn json_obj(entries: impl IntoIterator<Item = (&'static str, J)>) -> J {
    let mut m = Map::new();
    for (k, v) in entries {
        m.insert(k.to_string(), v);
    }
    J::Object(m)
}

fn render_polled<T>(
    items: impl IntoIterator<Item = T>,
    poll: &mut impl FnMut(EntityBodyPhase) -> Result<()>,
    mut render: impl FnMut(&T) -> J,
) -> Result<J> {
    let mut out = Vec::new();
    for (i, item) in items.into_iter().enumerate() {
        if i & 255 == 0 {
            poll(EntityBodyPhase::Render)?;
        }
        out.push(render(&item));
    }
    Ok(J::Array(out))
}

/// The JSON of what the ontology says about one entity (spec F21 §2.1): its kinds,
/// labels and annotations, and for each kind the accessors of that kind. A kind the
/// IRI does not have, or an IRI with no kind, is `NotFound`.
pub fn entity_body(
    name: &str,
    o: &Opened,
    req: &OntologyRequest,
    r: &Renderer,
    q: &EntityQuery,
    opts: &QueryOptions,
) -> Result<J> {
    entity_body_with_poll(name, o, req, r, q, opts, |_| super::check(opts))
}

fn entity_body_with_poll(
    name: &str,
    o: &Opened,
    req: &OntologyRequest,
    r: &Renderer,
    q: &EntityQuery,
    opts: &QueryOptions,
    mut poll: impl FnMut(EntityBodyPhase) -> Result<()>,
) -> Result<J> {
    let onto = &o.ontology;
    let iri = q.iri.as_str();
    let kinds: Vec<EntityKind> = match q.kind {
        Some(k) => {
            o.entity(k, iri, opts)?;
            vec![k]
        }
        None => o.kinds(iri, opts)?,
    };
    if kinds.is_empty() {
        return Err(Error::NotFound(format!(
            "the ontology neither declares nor uses <{iri}> as an entity"
        )));
    }
    let mut truncated = false;
    let mut j = opened_json(name, o, req);
    j["iri"] = json!(iri);
    j["kinds"] = json!(kinds.iter().map(|k| k.name()).collect::<Vec<_>>());
    poll(EntityBodyPhase::AnnotationsScan)?;
    let mut raw_labels: BTreeSet<sparkles_owl::Literal> = BTreeSet::new();
    let mut raw_annotations: BTreeSet<sparkles_owl::Annotation> = BTreeSet::new();
    for (i, ax) in onto.axiom_set().enumerate() {
        if i & 255 == 0 {
            poll(EntityBodyPhase::AnnotationsScan)?;
        }
        if let AxiomKind::AnnotationAssertion(p, sparkles_owl::AnnotationSubject::Iri(s), v) =
            &ax.kind
            && s.as_str() == iri
        {
            if p.as_str() == "http://www.w3.org/2000/01/rdf-schema#label"
                && let sparkles_owl::AnnotationValue::Literal(l) = v
            {
                raw_labels.insert(l.clone());
            }
            raw_annotations.insert(sparkles_owl::Annotation {
                property: p.clone(),
                value: v.clone(),
                annotations: ax.annotations.clone(),
            });
        }
    }
    j["labels"] = render_polled(&raw_labels, &mut poll, |l| sparkles_owl::json::literal(l))?;
    j["annotations"] = render_polled(
        &raw_annotations,
        &mut poll,
        |a| json!({ "ofn": r.annotation(a), "annotation": sparkles_owl::json::annotation(a) }),
    )?;
    for k in &kinds {
        poll(EntityBodyPhase::StructuralScan)?;
        match k {
            EntityKind::Class => {
                let c = sparkles_owl::Class::new(iri);
                let ce = ClassExpression::from(c.clone());
                let mut instances: Vec<J> = Vec::new();
                let mut seen: BTreeSet<Individual> = BTreeSet::new();
                let mut each = |i: Individual| {
                    if seen.insert(i.clone()) {
                        if instances.len() >= q.limit {
                            truncated = true;
                            return false;
                        }
                        instances.push(individual_json(&i, r));
                    }
                    true
                };
                if q.assertions {
                    o.instances_with_poll(
                        &c,
                        opts,
                        |i, _| Ok(each(i)),
                        |_| poll(EntityBodyPhase::AssertionPrepass),
                    )?;
                }
                let mut raw_instances: BTreeSet<Individual> = BTreeSet::new();
                let mut raw_super: BTreeSet<ClassExpression> = BTreeSet::new();
                let mut raw_sub: BTreeSet<ClassExpression> = BTreeSet::new();
                let mut raw_eq: BTreeSet<ClassExpression> = BTreeSet::new();
                let mut raw_disj: BTreeSet<ClassExpression> = BTreeSet::new();
                let mut raw_disj_unions: Vec<&sparkles_owl::Multiset<ClassExpression>> = Vec::new();
                let mut raw_keys: Vec<(
                    &BTreeSet<ObjectPropertyExpression>,
                    &BTreeSet<sparkles_owl::DataProperty>,
                )> = Vec::new();
                for (idx, ax) in onto.axiom_set().enumerate() {
                    if idx & 255 == 0 {
                        poll(EntityBodyPhase::StructuralScan)?;
                    }
                    match &ax.kind {
                        AxiomKind::ClassAssertion(x, i) if !q.assertions && *x == ce => {
                            raw_instances.insert(i.clone());
                        }
                        AxiomKind::SubClassOf(a, b) => {
                            if *a == ce {
                                raw_super.insert(b.clone());
                            }
                            if *b == ce {
                                raw_sub.insert(a.clone());
                            }
                        }
                        AxiomKind::EquivalentClasses(cs) => {
                            extend_other_set(&mut raw_eq, cs, &ce, &mut poll)?;
                        }
                        AxiomKind::DisjointClasses(cs) => {
                            extend_other_operands(&mut raw_disj, cs, &ce, &mut poll)?;
                        }
                        AxiomKind::DisjointUnion(x, cs) => {
                            extend_other_operands(&mut raw_disj, cs, &ce, &mut poll)?;
                            if *x == c {
                                raw_disj_unions.push(cs);
                            }
                        }
                        AxiomKind::HasKey(x, ops, dps) if *x == ce => {
                            raw_keys.push((ops, dps));
                        }
                        _ => {}
                    }
                }
                if !q.assertions {
                    for (idx, i) in raw_instances.into_iter().enumerate() {
                        if idx & 255 == 0 {
                            poll(EntityBodyPhase::Render)?;
                        }
                        if !each(i) {
                            break;
                        }
                    }
                }
                let super_classes = render_polled(&raw_super, &mut poll, |x| ce_json(x, r))?;
                let sub_classes = render_polled(&raw_sub, &mut poll, |x| ce_json(x, r))?;
                let equivalent_classes = render_polled(&raw_eq, &mut poll, |x| ce_json(x, r))?;
                let disjoint_classes = render_polled(&raw_disj, &mut poll, |x| ce_json(x, r))?;
                let mut disjoint_unions = Vec::with_capacity(raw_disj_unions.len());
                let mut prev_union: Option<&sparkles_owl::Multiset<ClassExpression>> = None;
                for (idx, cs) in raw_disj_unions.into_iter().enumerate() {
                    if idx & 255 == 0 {
                        poll(EntityBodyPhase::Render)?;
                    }
                    if let Some(prev) = prev_union
                        && iters_eq_polled(prev.iter(), cs.iter(), &mut poll)?
                    {
                        continue;
                    }
                    prev_union = Some(cs);
                    disjoint_unions.push(render_polled(cs.iter(), &mut poll, |x| ce_json(x, r))?);
                }
                let mut keys = Vec::with_capacity(raw_keys.len());
                let mut prev_key: Option<(
                    &BTreeSet<ObjectPropertyExpression>,
                    &BTreeSet<sparkles_owl::DataProperty>,
                )> = None;
                for (idx, (ps, ds)) in raw_keys.into_iter().enumerate() {
                    if idx & 255 == 0 {
                        poll(EntityBodyPhase::Render)?;
                    }
                    if let Some((prev_ps, prev_ds)) = prev_key
                        && iters_eq_polled(prev_ps.iter(), ps.iter(), &mut poll)?
                        && iters_eq_polled(prev_ds.iter(), ds.iter(), &mut poll)?
                    {
                        continue;
                    }
                    prev_key = Some((ps, ds));
                    keys.push(json_obj([
                        (
                            "objectProperties",
                            render_polled(ps.iter(), &mut poll, |x| ope_json(x, r))?,
                        ),
                        (
                            "dataProperties",
                            render_polled(ds.iter(), &mut poll, |d| J::from(d.as_str()))?,
                        ),
                    ]));
                }
                j["class"] = json_obj([
                    ("superClasses", super_classes),
                    ("subClasses", sub_classes),
                    ("equivalentClasses", equivalent_classes),
                    ("disjointClasses", disjoint_classes),
                    ("disjointUnions", J::Array(disjoint_unions)),
                    ("keys", J::Array(keys)),
                    ("instances", J::Array(instances)),
                ]);
            }
            EntityKind::ObjectProperty => {
                let p = ObjectPropertyExpression::from(sparkles_owl::ObjectProperty::new(iri));
                let mut raw_domains: BTreeSet<ClassExpression> = BTreeSet::new();
                let mut raw_ranges: BTreeSet<ClassExpression> = BTreeSet::new();
                let mut raw_super: BTreeSet<ObjectPropertyExpression> = BTreeSet::new();
                let mut raw_sub: BTreeSet<SubObjectPropertyExpression> = BTreeSet::new();
                let mut raw_eq: BTreeSet<ObjectPropertyExpression> = BTreeSet::new();
                let mut raw_disj: BTreeSet<ObjectPropertyExpression> = BTreeSet::new();
                let mut raw_inv: BTreeSet<ObjectPropertyExpression> = BTreeSet::new();
                let mut raw_chars: BTreeSet<AxiomType> = BTreeSet::new();
                for (idx, ax) in onto.axiom_set().enumerate() {
                    if idx & 255 == 0 {
                        poll(EntityBodyPhase::StructuralScan)?;
                    }
                    match &ax.kind {
                        AxiomKind::ObjectPropertyDomain(x, c) if *x == p => {
                            raw_domains.insert(c.clone());
                        }
                        AxiomKind::ObjectPropertyRange(x, c) if *x == p => {
                            raw_ranges.insert(c.clone());
                        }
                        AxiomKind::SubObjectPropertyOf(a, b) => {
                            if let SubObjectPropertyExpression::Expression(x) = a
                                && *x == p
                            {
                                raw_super.insert(b.clone());
                            }
                            if *b == p {
                                raw_sub.insert(a.clone());
                            }
                        }
                        AxiomKind::EquivalentObjectProperties(ps) => {
                            extend_other_set(&mut raw_eq, ps, &p, &mut poll)?;
                        }
                        AxiomKind::DisjointObjectProperties(ps) => {
                            extend_other_operands(&mut raw_disj, ps, &p, &mut poll)?;
                        }
                        AxiomKind::InverseObjectProperties(a, b) => {
                            if *a == p {
                                raw_inv.insert(b.clone());
                            }
                            if *b == p {
                                raw_inv.insert(a.clone());
                            }
                        }
                        AxiomKind::FunctionalObjectProperty(x)
                        | AxiomKind::InverseFunctionalObjectProperty(x)
                        | AxiomKind::ReflexiveObjectProperty(x)
                        | AxiomKind::IrreflexiveObjectProperty(x)
                        | AxiomKind::SymmetricObjectProperty(x)
                        | AxiomKind::AsymmetricObjectProperty(x)
                        | AxiomKind::TransitiveObjectProperty(x)
                            if *x == p =>
                        {
                            raw_chars.insert(ax.axiom_type());
                        }
                        _ => {}
                    }
                }
                j["objectProperty"] = json_obj([
                    (
                        "domains",
                        render_polled(&raw_domains, &mut poll, |x| ce_json(x, r))?,
                    ),
                    (
                        "ranges",
                        render_polled(&raw_ranges, &mut poll, |x| ce_json(x, r))?,
                    ),
                    (
                        "superProperties",
                        render_polled(&raw_super, &mut poll, |x| ope_json(x, r))?,
                    ),
                    (
                        "subProperties",
                        render_polled(&raw_sub, &mut poll, |x| sub_ope_json(x, r))?,
                    ),
                    (
                        "equivalentProperties",
                        render_polled(&raw_eq, &mut poll, |x| ope_json(x, r))?,
                    ),
                    (
                        "disjointProperties",
                        render_polled(&raw_disj, &mut poll, |x| ope_json(x, r))?,
                    ),
                    (
                        "inverseProperties",
                        render_polled(&raw_inv, &mut poll, |x| ope_json(x, r))?,
                    ),
                    (
                        "characteristics",
                        render_polled(&raw_chars, &mut poll, |t| J::from(t.name()))?,
                    ),
                ]);
            }
            EntityKind::DataProperty => {
                let p = sparkles_owl::DataProperty::new(iri);
                let mut raw_domains: BTreeSet<ClassExpression> = BTreeSet::new();
                let mut raw_ranges: BTreeSet<DataRange> = BTreeSet::new();
                let mut raw_super: BTreeSet<sparkles_owl::DataProperty> = BTreeSet::new();
                let mut raw_sub: BTreeSet<sparkles_owl::DataProperty> = BTreeSet::new();
                let mut raw_eq: BTreeSet<sparkles_owl::DataProperty> = BTreeSet::new();
                let mut raw_disj: BTreeSet<sparkles_owl::DataProperty> = BTreeSet::new();
                let mut functional = false;
                for (idx, ax) in onto.axiom_set().enumerate() {
                    if idx & 255 == 0 {
                        poll(EntityBodyPhase::StructuralScan)?;
                    }
                    match &ax.kind {
                        AxiomKind::DataPropertyDomain(x, c) if *x == p => {
                            raw_domains.insert(c.clone());
                        }
                        AxiomKind::DataPropertyRange(x, dr) if *x == p => {
                            raw_ranges.insert(dr.clone());
                        }
                        AxiomKind::SubDataPropertyOf(a, b) => {
                            if *a == p {
                                raw_super.insert(b.clone());
                            }
                            if *b == p {
                                raw_sub.insert(a.clone());
                            }
                        }
                        AxiomKind::EquivalentDataProperties(ps) => {
                            extend_other_set(&mut raw_eq, ps, &p, &mut poll)?;
                        }
                        AxiomKind::DisjointDataProperties(ps) => {
                            extend_other_operands(&mut raw_disj, ps, &p, &mut poll)?;
                        }
                        AxiomKind::FunctionalDataProperty(x) if *x == p => {
                            functional = true;
                        }
                        _ => {}
                    }
                }
                j["dataProperty"] = json_obj([
                    (
                        "domains",
                        render_polled(&raw_domains, &mut poll, |x| ce_json(x, r))?,
                    ),
                    (
                        "ranges",
                        render_polled(&raw_ranges, &mut poll, |d| dr_json(d, r))?,
                    ),
                    (
                        "superProperties",
                        render_polled(&raw_super, &mut poll, |d| J::from(d.as_str()))?,
                    ),
                    (
                        "subProperties",
                        render_polled(&raw_sub, &mut poll, |d| J::from(d.as_str()))?,
                    ),
                    (
                        "equivalentProperties",
                        render_polled(&raw_eq, &mut poll, |d| J::from(d.as_str()))?,
                    ),
                    (
                        "disjointProperties",
                        render_polled(&raw_disj, &mut poll, |d| J::from(d.as_str()))?,
                    ),
                    ("functional", J::Bool(functional)),
                ]);
            }
            EntityKind::AnnotationProperty => {
                let p = sparkles_owl::AnnotationProperty::new(iri);
                let mut raw_super: BTreeSet<sparkles_owl::AnnotationProperty> = BTreeSet::new();
                let mut raw_sub: BTreeSet<sparkles_owl::AnnotationProperty> = BTreeSet::new();
                let mut raw_domains: BTreeSet<sparkles_owl::Iri> = BTreeSet::new();
                let mut raw_ranges: BTreeSet<sparkles_owl::Iri> = BTreeSet::new();
                for (idx, ax) in onto.axiom_set().enumerate() {
                    if idx & 255 == 0 {
                        poll(EntityBodyPhase::StructuralScan)?;
                    }
                    match &ax.kind {
                        AxiomKind::SubAnnotationPropertyOf(a, b) => {
                            if *a == p {
                                raw_super.insert(b.clone());
                            }
                            if *b == p {
                                raw_sub.insert(a.clone());
                            }
                        }
                        AxiomKind::AnnotationPropertyDomain(x, d) if *x == p => {
                            raw_domains.insert(d.clone());
                        }
                        AxiomKind::AnnotationPropertyRange(x, d) if *x == p => {
                            raw_ranges.insert(d.clone());
                        }
                        _ => {}
                    }
                }
                j["annotationProperty"] = json_obj([
                    (
                        "superProperties",
                        render_polled(&raw_super, &mut poll, |d| J::from(d.as_str()))?,
                    ),
                    (
                        "subProperties",
                        render_polled(&raw_sub, &mut poll, |d| J::from(d.as_str()))?,
                    ),
                    (
                        "domains",
                        render_polled(&raw_domains, &mut poll, |x| J::from(x.as_str()))?,
                    ),
                    (
                        "ranges",
                        render_polled(&raw_ranges, &mut poll, |x| J::from(x.as_str()))?,
                    ),
                ]);
            }
            EntityKind::Datatype => {
                let d = sparkles_owl::Datatype::new(iri);
                let mut raw_defs: BTreeSet<DataRange> = BTreeSet::new();
                for (idx, ax) in onto.axiom_set().enumerate() {
                    if idx & 255 == 0 {
                        poll(EntityBodyPhase::StructuralScan)?;
                    }
                    if let AxiomKind::DatatypeDefinition(x, dr) = &ax.kind
                        && *x == d
                    {
                        raw_defs.insert(dr.clone());
                    }
                }
                j["datatype"] = json_obj([(
                    "definitions",
                    render_polled(&raw_defs, &mut poll, |x| dr_json(x, r))?,
                )]);
            }
            EntityKind::NamedIndividual => {
                let i = Individual::named(iri);
                let mut types: Vec<J> = Vec::new();
                let mut assertions: Vec<J> = Vec::new();
                let (same, different) = if q.assertions {
                    let mut seen: BTreeSet<ClassExpression> = BTreeSet::new();
                    o.types_of_with_poll(
                        &i,
                        opts,
                        |c, _| {
                            if seen.insert(c.clone()) {
                                if types.len() >= q.limit {
                                    truncated = true;
                                    return Ok(false);
                                }
                                types.push(ce_json(&c, r));
                            }
                            Ok(true)
                        },
                        |_| poll(EntityBodyPhase::AssertionPrepass),
                    )?;
                    o.property_assertions_with_poll(
                        &i,
                        opts,
                        |ax, g| {
                            if assertions.len() >= q.limit {
                                truncated = true;
                                return Ok(false);
                            }
                            assertions.push(axiom_json(ax, Some(o.graph_name(g)), r));
                            Ok(true)
                        },
                        |_| poll(EntityBodyPhase::AssertionPrepass),
                    )?;
                    let mut same: BTreeSet<Individual> = BTreeSet::new();
                    let mut different: BTreeSet<Individual> = BTreeSet::new();
                    // each list fills to the limit on its own, and the stream stops
                    // once both are cut
                    let (mut same_cut, mut different_cut) = (false, false);
                    o.equalities_with_poll(
                        &i,
                        opts,
                        |ax, _, p| {
                            match &ax.kind {
                                AxiomKind::SameIndividual(set) => {
                                    for (idx, x) in set.iter().filter(|x| **x != i).enumerate() {
                                        if idx & 255 == 0 {
                                            p()?;
                                        }
                                        if same.contains(x) {
                                            continue;
                                        }
                                        if same.len() >= q.limit {
                                            same_cut = true;
                                            truncated = true;
                                            break;
                                        }
                                        same.insert(x.clone());
                                    }
                                }
                                AxiomKind::DifferentIndividuals(bag) => {
                                    let mut skipped = false;
                                    for (idx, x) in bag
                                        .iter()
                                        .filter(|x| {
                                            if !skipped && **x == i {
                                                skipped = true;
                                                false
                                            } else {
                                                true
                                            }
                                        })
                                        .enumerate()
                                    {
                                        if idx & 255 == 0 {
                                            p()?;
                                        }
                                        if different.contains(x) {
                                            continue;
                                        }
                                        if different.len() >= q.limit {
                                            different_cut = true;
                                            truncated = true;
                                            break;
                                        }
                                        different.insert(x.clone());
                                    }
                                }
                                _ => return Ok(true),
                            }
                            Ok(!(same_cut && different_cut))
                        },
                        |_| poll(EntityBodyPhase::AssertionPrepass),
                    )?;
                    (same, different)
                } else {
                    let mut raw_types: BTreeSet<ClassExpression> = BTreeSet::new();
                    let mut raw_assertions: BTreeSet<&Axiom> = BTreeSet::new();
                    let mut same: BTreeSet<Individual> = BTreeSet::new();
                    let mut different: BTreeSet<Individual> = BTreeSet::new();
                    for (idx, ax) in onto.axiom_set().enumerate() {
                        if idx & 255 == 0 {
                            poll(EntityBodyPhase::StructuralScan)?;
                        }
                        match &ax.kind {
                            AxiomKind::ClassAssertion(c, x) if *x == i => {
                                raw_types.insert(c.clone());
                            }
                            AxiomKind::ObjectPropertyAssertion(_, s, _)
                            | AxiomKind::NegativeObjectPropertyAssertion(_, s, _)
                            | AxiomKind::DataPropertyAssertion(_, s, _)
                            | AxiomKind::NegativeDataPropertyAssertion(_, s, _)
                                if *s == i =>
                            {
                                raw_assertions.insert(ax);
                            }
                            AxiomKind::SameIndividual(is) => {
                                extend_other_set(&mut same, is, &i, &mut poll)?;
                            }
                            AxiomKind::DifferentIndividuals(is) => {
                                extend_other_operands(&mut different, is, &i, &mut poll)?;
                            }
                            _ => {}
                        }
                    }
                    for (idx, c) in raw_types.iter().enumerate() {
                        if idx & 255 == 0 {
                            poll(EntityBodyPhase::Render)?;
                        }
                        if types.len() >= q.limit {
                            truncated = true;
                            break;
                        }
                        types.push(ce_json(c, r));
                    }
                    for (idx, ax) in raw_assertions.iter().enumerate() {
                        if idx & 255 == 0 {
                            poll(EntityBodyPhase::Render)?;
                        }
                        if assertions.len() >= q.limit {
                            truncated = true;
                            break;
                        }
                        let g = onto.axioms.get(ax).and_then(|v| v.first()).map(|x| x.graph);
                        assertions.push(axiom_json(ax, g.map(|g| o.graph_name(g)), r));
                    }
                    (same, different)
                };
                j["namedIndividual"] = json_obj([
                    ("types", J::Array(types)),
                    (
                        "sameIndividuals",
                        render_polled(&same, &mut poll, |x| individual_json(x, r))?,
                    ),
                    (
                        "differentIndividuals",
                        render_polled(&different, &mut poll, |x| individual_json(x, r))?,
                    ),
                    ("assertions", J::Array(assertions)),
                ]);
            }
        }
    }
    j["assertions"] = json!(q.assertions);
    j["truncated"] = json!(truncated);
    Ok(j)
}

// ------------------------------------------------------------- requests ------

/// The operations [`call`] answers, in the names of the bindings' surface keys.
pub const OPERATIONS: [&str; 16] = [
    "summary",
    "axioms",
    "entities",
    "entity",
    "check",
    "edit",
    "removeEntity",
    "diff",
    "classify",
    "search",
    "parse",
    "dlQuery",
    "hierarchy",
    "individuals",
    "keptClassification",
    "term",
];

/// The members each operation reads besides those that name the ontology.
fn members(op: &str) -> &'static [&'static str] {
    match op {
        "summary" => &["metrics", "view"],
        "axioms" => &[
            "type",
            "about",
            "assertions",
            "limit",
            "offset",
            "classification",
            "elOnly",
            "resultId",
        ],
        "entities" => &["kind", "limit", "offset"],
        "entity" => &[
            "iri",
            "kind",
            "assertions",
            "limit",
            "classification",
            "elOnly",
            "resultId",
            "lang",
        ],
        "check" => &["profiles", "assertions", "maxViolations"],
        "edit" => &["refactor", "add", "remove", "declare", "target", "message"],
        "removeEntity" => &["iri", "message"],
        "diff" => &["from", "to", "assertions", "limit", "semantic"],
        "search" => &[
            "q",
            "kind",
            "lang",
            "limit",
            "offset",
            "fuzzy",
            "definitions",
        ],
        "classify" => &[
            "justify",
            "assertions",
            "elOnly",
            "target",
            "message",
            "about",
            "nodes",
            "limit",
            "offset",
            "threads",
            "partial",
            "strict",
            "expansion",
            "projection",
            "lang",
        ],
        "parse" => &["text", "as"],
        "hierarchy" => &[
            "sourceId",
            "after",
            "kind",
            "iri",
            "ancestors",
            "limit",
            "offset",
            "scheme",
            "deprecated",
            "lang",
        ],
        "individuals" => &[
            "type", "untyped", "iri", "after", "limit", "lang", "sourceId",
        ],
        "keptClassification" => &[
            "part",
            "about",
            "offset",
            "limit",
            "resultId",
            "lang",
            "assertions",
            "elOnly",
        ],
        "term" => &["iri", "mentions", "incoming", "lang", "sourceId"],
        "dlQuery" => &[
            "expression",
            "syntax",
            "reasoning",
            "elOnly",
            "answers",
            "limit",
            "threads",
            "maxDerived",
        ],
        _ => &[],
    }
}

const ONTOLOGY_MEMBERS: [&str; 5] = ["graph", "imports", "mode", "at", "inferences"];

fn bad(m: impl Into<String>) -> Error {
    Error::invalid(m.into())
}

fn graph_ref(s: &str) -> Result<GraphRef> {
    GraphRef::parse(s.trim_start_matches('<').trim_end_matches('>')).map_err(bad)
}

fn boolean(a: &Map<String, J>, k: &str) -> Result<Option<bool>> {
    match a.get(k) {
        None | Some(J::Null) => Ok(None),
        Some(J::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(bad(format!("{k}: true or false"))),
    }
}

fn string<'a>(a: &'a Map<String, J>, k: &str) -> Result<Option<&'a str>> {
    match a.get(k) {
        None | Some(J::Null) => Ok(None),
        Some(J::String(s)) => Ok(Some(s)),
        Some(_) => Err(bad(format!("{k}: a string"))),
    }
}

/// The expansion strategy that `expansion` names: `cautious`, the default, or `eager`.
pub fn expansion_of(s: Option<&str>) -> Result<sparkles_owl::classify::Expansion> {
    use sparkles_owl::classify::Expansion;
    match s {
        None | Some("cautious") => Ok(Expansion::Cautious),
        Some("eager") => Ok(Expansion::Eager),
        Some(x) => Err(bad(format!("expansion: cautious or eager, not '{x}'"))),
    }
}

fn number(a: &Map<String, J>, k: &str, min: usize, max: usize) -> Result<Option<usize>> {
    match a.get(k) {
        None | Some(J::Null) => Ok(None),
        Some(v) => {
            // the bindings send 64-bit integers as strings or numbers
            let n = match v {
                J::Number(n) => n.as_u64(),
                J::String(s) => s.parse::<u64>().ok(),
                _ => None,
            };
            n.filter(|n| (min as u64..=max as u64).contains(n))
                .map(|n| n as usize)
                .map(Some)
                .ok_or_else(|| bad(format!("{k}: an integer from {min} to {max}")))
        }
    }
}

fn at_of(v: &J, k: &str) -> Result<At> {
    match v {
        J::String(s) => s.parse::<At>().map_err(|e| bad(format!("{k}: {e}"))),
        J::Number(n) => n
            .as_u64()
            .map(At::Commit)
            .ok_or_else(|| bad(format!("{k}: a commit number or a selector"))),
        _ => Err(bad(format!("{k}: a commit number or a selector"))),
    }
}

/// The ontology the members of `a` name: `graph`, `imports`, `mode`, `at` and
/// `inferences`.
pub fn request_of(a: &Map<String, J>) -> Result<OntologyRequest> {
    let mut req = OntologyRequest::default();
    match a.get("graph") {
        None | Some(J::Null) => {}
        Some(J::String(g)) => req.graphs = vec![graph_ref(g)?],
        Some(J::Array(v)) => {
            req.graphs = v
                .iter()
                .map(|g| {
                    g.as_str()
                        .ok_or_else(|| bad("graph: a string or a list of strings"))
                        .and_then(graph_ref)
                })
                .collect::<Result<_>>()?;
        }
        Some(_) => return Err(bad("graph: a string or a list of strings")),
    }
    if let Some(b) = boolean(a, "imports")? {
        req.imports = if b {
            ImportMode::Dataset
        } else {
            ImportMode::None
        };
    }
    if let Some(m) = string(a, "mode")? {
        req.mode = read::Mode::parse(m)
            .ok_or_else(|| bad(format!("mode must be lenient or strict, not '{m}'")))?;
    }
    if let Some(v) = a.get("at").filter(|v| !v.is_null()) {
        req.at = Some(at_of(v, "at")?);
    }
    req.inferences = boolean(a, "inferences")?.unwrap_or(false);
    Ok(req)
}

/// An axiom in its JSON form or in functional-style syntax with `prefixes`.
pub fn axiom_of(v: &J, at: &str, prefixes: &[(String, String)]) -> Result<Axiom> {
    match v {
        J::String(s) => {
            sparkles_owl::ofn_read::parse_axiom(s, prefixes).map_err(|e| bad(format!("{at}: {e}")))
        }
        J::Object(_) => sparkles_owl::json::read_axiom(v).map_err(|e| bad(format!("{at}: {e}"))),
        _ => Err(bad(format!(
            "{at}: an axiom in functional-style syntax or in its JSON form"
        ))),
    }
}

fn axioms_of(a: &Map<String, J>, k: &str, prefixes: &[(String, String)]) -> Result<Vec<Axiom>> {
    match a.get(k) {
        None | Some(J::Null) => Ok(Vec::new()),
        Some(J::Array(v)) => v
            .iter()
            .enumerate()
            .map(|(i, x)| axiom_of(x, &format!("{k}[{i}]"), prefixes))
            .collect(),
        Some(_) => Err(bad(format!("{k}: a list of axioms"))),
    }
}

fn profiles_of(a: &Map<String, J>) -> Result<Vec<Profile>> {
    let ps = match a.get("profiles") {
        None | Some(J::Null) => Vec::new(),
        Some(J::String(s)) => parse_profiles(s)?,
        Some(J::Array(v)) => {
            let mut ps = Vec::new();
            for x in v {
                let s = x
                    .as_str()
                    .ok_or_else(|| bad("profiles: a list of el, ql, rl and dl"))?;
                ps.extend(parse_profiles(s)?);
            }
            ps
        }
        Some(_) => return Err(bad("profiles: a list of el, ql, rl and dl")),
    };
    Ok(if ps.is_empty() { vec![Profile::Dl] } else { ps })
}

/// Answer the ontology operation `op` with the arguments `args`, a JSON object, in the
/// JSON forms of the HTTP routes. The operations and their members:
///
/// - `summary`: the summary of `GET /$/ontology/{ds}`, with optional `metrics`, or with
///   `view: "head"` the head of `GET /$/ontology/{ds}?view=head`, which leaves out the
///   axiom counts, the triples and the diagnostics and needs no mapping of the whole
///   graph.
/// - `axioms`: a page of `GET /$/ontology/{ds}/axioms`, with `type` (a list such as
///   `SubClassOf,ClassAssertion`), `about` (an IRI), `assertions`, `limit` and
///   `offset`. `about` an IRI the ontology neither declares nor uses is `NotFound`.
/// - `entities`: a page of `GET /$/ontology/{ds}/entities`, with `kind` (a list such as
///   `Class,ObjectProperty`), `limit` and `offset`.
/// - `entity`: what `GET /$/ontology/{ds}/entity` says about the entity `iri`, with
///   `kind`, `assertions` and `limit`.
/// - `check`: the reports of `POST /$/ontology/{ds}/check`, with `profiles`,
///   `assertions` and `maxViolations`.
/// - `edit`: what `POST /$/ontology/{ds}/axioms` did, with `add`, `remove`, `declare`,
///   `target` and `message`. `opts.write` carries the commit's other options.
/// - `removeEntity`: an edit that removes the entity `iri`.
/// - `diff`: the diff of `GET /$/ontology/{ds}/diff`, with `from`, `to` (the head by
///   default), `assertions` and `limit`.
/// - `search`: the entities of `GET /$/ontology/{ds}/search` that match `q`, with `kind`
///   (a list such as `class,property`), `lang` (the caller's languages, most preferred
///   first), `limit`, `offset`, `fuzzy` and `definitions`.
/// - `classify`: the OWL 2 EL classification of `POST /$/ontology/{ds}/classify`, with
///   `assertions` (true by default, false for the terminology alone), `target` and `message` (write the taxonomy to that graph), `about` (a
///   class to describe), `nodes` (list the taxonomy's nodes), `limit`, `offset`,
///   `threads`, `partial` (answer what a run stopped part way proved) and `expansion`
///   (`cautious` or `eager`).
/// - `parse`: Manchester `text` read against the ontology, as
///   `POST /$/ontology/{ds}/parse` answers it, with `as` (`classExpression`, the
///   default, `dataRange`, `individual`, `literal` or `axiom`).
/// - `dlQuery`: the DL query of `POST /$/ontology/{ds}/dl-query`, with `expression`
///   (Manchester text, functional-style text with `syntax: "functional"`, or the JSON
///   form), `reasoning` (`auto`, `el` or `rl`), `answers` (a list of
///   [`DlAnswers::NAMES`]), `limit`, `threads` and `maxDerived`.
pub fn call(ds: &Dataset, op: &str, args: &J, opts: &QueryOptions) -> Result<J> {
    call_on(&ds.ontology(), op, args, opts)
}

/// The operations [`call_at`] answers at a pinned snapshot: the reads of the kept
/// classification, of a materialization and of a frame projection, which a read
/// transaction or a historical view on a binding answers at its own commit.
pub const PINNED_OPERATIONS: [&str; 7] = [
    "keptClassification",
    "axioms",
    "entity",
    "classify",
    "hierarchy",
    "individuals",
    "term",
];

/// As [`call`], with every read at `snap`, a snapshot of `ds` that a read transaction or
/// a historical view holds ([`super::Ontologies::at_snapshot`]). Only these reads of
/// [`PINNED_OPERATIONS`] are answered, checked before anything is read:
/// `keptClassification`, `axioms` and `entity` with `classification: "kept"`,
/// `hierarchy`, `individuals` and `term` with `inferences: true`, and `classify` with
/// `projection: "frame"` and no target, since a pinned read writes nothing.
pub fn call_at(
    ds: &Dataset,
    snap: std::sync::Arc<crate::store::Snapshot>,
    op: &str,
    args: &J,
    opts: &QueryOptions,
) -> Result<J> {
    if !PINNED_OPERATIONS.contains(&op) {
        return Err(bad(format!(
            "ontology.{op} reads the live dataset outside a transaction; a pinned read answers {}",
            PINNED_OPERATIONS.join(", ")
        )));
    }
    let empty = Map::new();
    let a = match args {
        J::Null => &empty,
        J::Object(o) => o,
        _ => return Err(bad("the arguments are a JSON object")),
    };
    pinned_variant(op, a)?;
    call_on(&ds.ontology().at_snapshot(snap), op, args, opts)
}

/// Refuse a variant of a [`PINNED_OPERATIONS`] operation that a pinned read does not
/// answer: an asserted entity or axiom read, an asserted browser read and a
/// classification without a frame projection or with a target.
fn pinned_variant(op: &str, a: &Map<String, J>) -> Result<()> {
    match op {
        "keptClassification" => Ok(()),
        "axioms" | "entity" => {
            if kept_selected(a)? {
                Ok(())
            } else {
                Err(bad(format!(
                    "a pinned ontology.{op} reads the kept classification: pass classification=kept"
                )))
            }
        }
        "hierarchy" | "individuals" | "term" => {
            if boolean(a, "inferences")? == Some(true) {
                Ok(())
            } else {
                Err(bad(format!(
                    "a pinned ontology.{op} reads the materialization: pass inferences=true"
                )))
            }
        }
        "classify" => {
            if projection_of(string(a, "projection")?)?.is_none() {
                return Err(bad(
                    "a pinned ontology.classify answers a frame projection: pass projection=frame",
                ));
            }
            if a.get("target").is_some_and(|t| !t.is_null()) {
                return Err(bad(
                    "a pinned ontology.classify writes nothing: leave out 'target'",
                ));
            }
            Ok(())
        }
        _ => Err(bad(format!("ontology.{op} has no pinned read"))),
    }
}

fn call_on(handle: &super::Ontologies, op: &str, args: &J, opts: &QueryOptions) -> Result<J> {
    let ds = &handle.ds;
    let empty = Map::new();
    let a = match args {
        J::Null => &empty,
        J::Object(o) => o,
        _ => return Err(bad("the arguments are a JSON object")),
    };
    if !OPERATIONS.contains(&op) {
        return Err(bad(format!(
            "unknown ontology operation '{op}': {}",
            OPERATIONS.join(", ")
        )));
    }
    let allowed = members(op);
    if let Some(k) = a
        .keys()
        .find(|k| !ONTOLOGY_MEMBERS.contains(&k.as_str()) && !allowed.contains(&k.as_str()))
    {
        return Err(bad(format!("unknown member '{k}' of ontology.{op}")));
    }
    if op == "keptClassification" && a.contains_key("inferences") {
        return Err(bad(
            "keptClassification does not take an inferences selector",
        ));
    }
    let fetching = a.get("imports").and_then(J::as_str) == Some("fetch");
    let req = if fetching {
        if !matches!(
            op,
            "summary"
                | "check"
                | "entity"
                | "entities"
                | "search"
                | "axioms"
                | "hierarchy"
                | "individuals"
                | "term"
                | "keptClassification"
        ) {
            return Err(bad("imports=fetch requires a live ontology read"));
        }
        let mut args = a.clone();
        args.insert("imports".into(), J::Bool(true));
        request_of(&args)?
    } else {
        request_of(a)?
    };
    // Parse and validate each operation against its effective dataset scope
    // before any LOAD. Keep the fetch credit through response construction.
    let read = |run: &dyn Fn(&QueryOptions) -> Result<J>| {
        if !fetching {
            return run(opts);
        }
        let mut fetch = req.clone();
        fetch.imports = ImportMode::Fetch;
        handle.with_fetched(&fetch, opts, |_, controls, fetched| {
            let mut answer = run(controls)?;
            answer["fetchedImports"] =
                J::Array(fetched.fetched.into_iter().map(J::String).collect());
            answer["fetchWarnings"] =
                J::Array(fetched.warnings.into_iter().map(J::String).collect());
            Ok(answer)
        })
    };
    let name = ds.name().unwrap_or("");
    if op == "keptClassification" {
        let query = kept_query_of(a)?;
        if fetching {
            query.validate(&req)?;
        }
        return read(&|opts| {
            let answer = handle.kept_classification(&req, &query, opts)?;
            kept_body(name, &answer)
        });
    }
    let r = renderer(ds);
    let prefixes: Vec<(String, String)> = ds.prefixes().into_iter().collect();
    match op {
        "summary" => {
            let metrics = boolean(a, "metrics")?.unwrap_or(false);
            let view = summary_view(string(a, "view")?)?;
            if view == SummaryView::Diagram {
                if metrics || fetching {
                    return Err(bad("diagram refuses metrics and imports=fetch"));
                }
                let opts = handle.anchored(opts)?;
                return diagram_body(name, &handle.open(&req, &opts)?, &req, &opts);
            }
            if view == SummaryView::Head {
                if metrics {
                    return Err(bad("metrics needs the full view"));
                }
                return read(&|opts| {
                    let h = handle.head(&req, opts)?;
                    Ok(head_body(name, &h, &req, &r))
                });
            }
            read(&|opts| {
                let opts = handle.anchored(opts)?;
                let o = handle.open(&req, &opts)?;
                let mut j = summary_body(name, &o, &req, &r);
                if metrics {
                    j["metrics"] = super::metrics::body(name, &o, &req, &r, &opts)?;
                }
                Ok(j)
            })
        }
        "axioms" if kept_selected(a)? => {
            let q = kept_axiom_query_of(a)?;
            if fetching {
                q.validate(&req)?;
            }
            // one deadline for the scan and the rendering of its rows
            read(&|opts| {
                let opts = handle.anchored(opts)?;
                let answer = handle.kept_axioms(&req, &q, &opts)?;
                kept_axioms_body(name, &answer, &r, &opts)
            })
        }
        "axioms" => {
            let q = AxiomQuery {
                types: string(a, "type")?.map(parse_axiom_types).transpose()?,
                about: string(a, "about")?
                    .map(|s| s.trim_start_matches('<').trim_end_matches('>').to_string()),
                assertions: boolean(a, "assertions")?.unwrap_or(false),
                limit: number(a, "limit", 1, MAX_LIMIT)?.unwrap_or(DEFAULT_LIMIT),
                offset: number(a, "offset", 0, usize::MAX)?.unwrap_or(0),
            };
            read(&|opts| {
                let opts = handle.anchored(opts)?;
                let o = handle.open(&req, &opts)?;
                let page = axiom_page(&o, &q, &opts)?;
                if let Some(about) = &q.about
                    && page.total == 0
                    && !mentioned(&o, about)
                {
                    return Err(Error::NotFound(format!(
                        "the ontology neither declares nor uses <{about}>"
                    )));
                }
                Ok(page_body(name, &o, &req, &r, &page))
            })
        }
        "entities" => {
            let kinds = string(a, "kind")?.map(parse_entity_kinds).transpose()?;
            let limit = number(a, "limit", 1, MAX_LIMIT)?.unwrap_or(DEFAULT_LIMIT);
            let offset = number(a, "offset", 0, usize::MAX)?.unwrap_or(0);
            read(&|opts| {
                let opts = handle.anchored(opts)?;
                let o = handle.open(&req, &opts)?;
                Ok(entities_body(name, &o, &req, kinds.as_ref(), limit, offset))
            })
        }
        "entity" => {
            let iri = string(a, "iri")?
                .ok_or_else(|| bad("iri names the entity"))?
                .trim_start_matches('<')
                .trim_end_matches('>')
                .to_string();
            let kind = match string(a, "kind")? {
                None => None,
                Some(k) => Some(EntityKind::parse(k).ok_or_else(|| {
                    bad(format!(
                        "unknown entity kind '{k}': {}",
                        EntityKind::ALL.map(|k| k.name()).join(", ")
                    ))
                })?),
            };
            let q = EntityQuery {
                iri,
                kind,
                assertions: boolean(a, "assertions")?.unwrap_or(false),
                limit: number(a, "limit", 1, MAX_LIMIT)?.unwrap_or(DEFAULT_LIMIT),
            };
            let kept = kept_entity_query_of(a, &q)?;
            if let Some(k) = &kept {
                k.validate(&req)?;
            }
            read(&|opts| {
                let opts = handle.anchored(opts)?;
                let o = handle.open(&req, &opts)?;
                let mut j = entity_body(name, &o, &req, &r, &q, &opts)?;
                if let Some(k) = &kept {
                    j["classification"] =
                        kept_entity_json(&handle.kept_entity_at_opened(&req, &o, k, &opts)?)?;
                }
                Ok(j)
            })
        }
        "check" => {
            let check = CheckRequest {
                profiles: profiles_of(a)?,
                assertions: boolean(a, "assertions")?.unwrap_or(true),
                max_violations: number(a, "maxViolations", 1, MAX_LIMIT)?
                    .unwrap_or(CheckRequest::default().max_violations),
            };
            read(&|opts| {
                let opts = handle.anchored(opts)?;
                let o = handle.open(&req, &opts)?;
                let reports = check_opened(&o, &check, &opts)?;
                Ok(check_body(name, &o, &req, &r, &reports, check.assertions))
            })
        }
        "edit" => {
            if let Some(value) = a.get("refactor") {
                if ["add", "remove", "target", "declare"]
                    .iter()
                    .any(|key| a.contains_key(*key))
                {
                    return Err(bad("refactor takes only graph selectors and a message"));
                }
                let op = serde_json::from_value(value.clone()).map_err(|e| bad(e.to_string()))?;
                let mut opts = opts.clone();
                if let Some(m) = string(a, "message")? {
                    opts.write.message = Some(std::sync::Arc::from(m));
                }
                let receipt = handle.refactor(&req, &op, &opts)?;
                return Ok(json!({"commit": receipt.commit.seq}));
            }
            let edit = EditRequest {
                add: axioms_of(a, "add", &prefixes)?,
                remove: axioms_of(a, "remove", &prefixes)?,
                declare: boolean(a, "declare")?,
                graph: string(a, "target")?.map(graph_ref).transpose()?,
                message: string(a, "message")?.map(str::to_string),
            };
            if edit.add.is_empty() && edit.remove.is_empty() {
                return Err(bad("name axioms to add or remove"));
            }
            let e = handle.edit(&req, &edit, opts)?;
            Ok(edit_body(&e, &r))
        }
        "removeEntity" => {
            let iri = string(a, "iri")?
                .ok_or_else(|| bad("iri names the entity to remove"))?
                .trim_start_matches('<')
                .trim_end_matches('>')
                .to_string();
            let mut opts = opts.clone();
            if let Some(m) = string(a, "message")? {
                opts.write.message = Some(std::sync::Arc::from(m));
            }
            let e = handle.remove_entity(&req, &iri, &opts)?;
            Ok(edit_body(&e, &r))
        }
        "diff" => {
            if req.at.is_some() {
                return Err(bad("a diff takes from and to, not at"));
            }
            let from = at_of(
                a.get("from")
                    .filter(|v| !v.is_null())
                    .ok_or_else(|| bad("from names the earlier commit"))?,
                "from",
            )?;
            let to = match a.get("to").filter(|v| !v.is_null()) {
                None => At::Head,
                Some(v) => at_of(v, "to")?,
            };
            let assertions = boolean(a, "assertions")?.unwrap_or(false);
            let limit = number(a, "limit", 1, MAX_LIMIT)?.unwrap_or(DIFF_LIMIT);
            let opts = handle.anchored(opts)?;
            let d = handle.diff(&req, &from, &to, assertions, &opts)?;
            let mut body = diff_body(name, &d, &req, assertions, limit, &r);
            if boolean(a, "semantic")?.unwrap_or(false) {
                handle.semantic_diff(&req, &mut body, &d, limit, &opts)?;
            }
            Ok(body)
        }
        "classify" => {
            if let Some(goal) = a.get("justify") {
                if a.keys().any(|k| {
                    !ONTOLOGY_MEMBERS.contains(&k.as_str())
                        && !matches!(k.as_str(), "assertions" | "justify")
                }) {
                    return Err(bad("justify only takes an ontology and assertions"));
                }
                return handle.justification_body(
                    name,
                    &req,
                    &axiom_of(goal, "justify", &prefixes)?,
                    boolean(a, "assertions")?.unwrap_or(true),
                    opts,
                );
            }
            let about = string(a, "about")?
                .map(|s| s.trim_start_matches('<').trim_end_matches('>').to_string());
            let c = ClassifyRequest {
                assertions: boolean(a, "assertions")?.unwrap_or(true),
                threads: number(a, "threads", 0, 1024)?.unwrap_or(0),
                target: string(a, "target")?.map(graph_ref).transpose()?,
                message: string(a, "message")?.map(str::to_string),
                about: about.clone(),
                el_only: boolean(a, "elOnly")?.unwrap_or(false),
                partial: boolean(a, "partial")?.unwrap_or(false),
                strict: boolean(a, "strict")?.unwrap_or(false),
                skip_coverage: false,
                expansion: expansion_of(string(a, "expansion")?)?,
            };
            let q = ClassifyQuery {
                about,
                nodes: boolean(a, "nodes")?.unwrap_or(false),
                limit: number(a, "limit", 1, MAX_LIMIT)?.unwrap_or(DEFAULT_LIMIT),
                offset: number(a, "offset", 0, usize::MAX)?.unwrap_or(0),
                projection: projection_of(string(a, "projection")?)?,
                languages: languages_of(a)?,
            };
            q.validate_projection(
                c.target.is_some(),
                false,
                a.get("lang").is_some_and(|v| !v.is_null()),
            )?;
            let out = handle.classify(&req, &c, opts)?;
            classify_body(name, &out, &req, &r, &q)
        }
        "parse" => {
            let text =
                string(a, "text")?.ok_or_else(|| bad("text: the Manchester text to read"))?;
            if string(a, "as")? == Some("document") {
                return document_body(text, &handle.anchored(opts)?);
            }
            let what = what_of(string(a, "as")?)?;
            let opts = handle.anchored(opts)?;
            let o = handle.open(&req, &opts)?;
            let parsed = handle.parse_manchester(&o, text, what, &opts)?;
            Ok(parse_body(
                name,
                &o,
                &req,
                &r,
                &handle.vocabulary(&o),
                what,
                &parsed,
            ))
        }
        "dlQuery" => {
            let (q, limit) = dl_query_of(a)?;
            let opts = handle.anchored(opts)?;
            let o = handle.open(&req, &opts)?;
            let q = dl_expression(handle, &o, a, q, &prefixes, &opts)?;
            let out = handle.dl_query_opened_admitted(o, &req, &q, &opts)?;
            Ok(dl_query_body(
                name,
                &out,
                &req,
                &r,
                &handle.vocabulary(&out.opened),
                limit,
            ))
        }
        "search" => {
            let s = search_request_of(a)?;
            if fetching && req.inferences {
                return Err(bad(
                    "the entity search cannot fetch imports with inferences",
                ));
            }
            read(&|opts| {
                let found = handle.search(&req, &s, opts)?;
                Ok(search_body(name, &s, &found))
            })
        }
        "hierarchy" => {
            let h = hierarchy_request_of(a)?;
            if fetching {
                browse::validate_fetch(&req, h.source_id.as_deref())?;
                if h.after.is_some() {
                    return Err(bad("after requires an inferred hierarchy"));
                }
            }
            read(&|opts| {
                let found = handle.hierarchy(&req, &h, opts)?;
                Ok(hierarchy_body(name, &h, &found))
            })
        }
        "individuals" => {
            let i = individuals_request_of(a)?;
            if fetching {
                browse::validate_fetch(&req, i.source_id.as_deref())?;
            }
            read(&|opts| {
                let found = handle.individuals(&req, &i, opts)?;
                Ok(individuals_body(name, &found))
            })
        }
        "term" => {
            let t = term_request_of(a)?;
            if fetching {
                browse::validate_fetch(&req, t.source_id.as_deref())?;
            }
            read(&|opts| {
                let page = handle.term(&req, &t, opts)?;
                Ok(term_body(name, &page, &r))
            })
        }
        _ => unreachable!("checked above"),
    }
}

/// A comma-separated string or a list of strings, each trimmed, empty ones left out.
fn list_of(a: &Map<String, J>, k: &str) -> Result<Vec<String>> {
    let items: Vec<String> = match a.get(k) {
        None | Some(J::Null) => Vec::new(),
        Some(J::String(s)) => s.split(',').map(str::to_string).collect(),
        Some(J::Array(v)) => v
            .iter()
            .map(|x| {
                x.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| bad(format!("{k}: a string or a list of strings")))
            })
            .collect::<Result<_>>()?,
        Some(_) => return Err(bad(format!("{k}: a string or a list of strings"))),
    };
    Ok(items
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect())
}

/// The kinds a comma-separated filter such as `class,property` names.
pub fn parse_search_kinds(names: &[String]) -> Result<Vec<search::Kind>> {
    let mut out: Vec<search::Kind> = Vec::new();
    for n in names {
        let ks = search::Kind::parse_filter(n).ok_or_else(|| {
            bad(format!(
                "unknown kind '{n}': {}",
                search::Kind::ALL.map(|k| k.name()).join(", ")
            ))
        })?;
        out.extend(ks);
    }
    out.sort();
    out.dedup();
    Ok(out)
}

/// The search a `search` request names.
pub fn search_request_of(a: &Map<String, J>) -> Result<search::SearchRequest> {
    let q = string(a, "q")?.ok_or_else(|| bad("q is the text searched for"))?;
    let mut s = search::SearchRequest::new(q);
    s.kinds = parse_search_kinds(&list_of(a, "kind")?)?;
    s.languages = list_of(a, "lang")?;
    for l in &s.languages {
        if oxilangtag::LanguageTag::parse(l.as_str()).is_err() {
            return Err(bad(format!("lang: '{l}' is not a BCP 47 language tag")));
        }
    }
    s.limit = number(a, "limit", 1, search::MAX_LIMIT)?.unwrap_or(search::DEFAULT_LIMIT);
    s.offset = number(a, "offset", 0, search::MAX_WINDOW)?.unwrap_or(0);
    s.fuzzy = boolean(a, "fuzzy")?.unwrap_or(true);
    s.definitions = boolean(a, "definitions")?.unwrap_or(true);
    s.validate()?;
    Ok(s)
}

pub fn languages_of(a: &Map<String, J>) -> Result<Vec<String>> {
    let langs = list_of(a, "lang")?;
    for l in &langs {
        if oxilangtag::LanguageTag::parse(l.as_str()).is_err() {
            return Err(bad(format!("lang: '{l}' is not a BCP 47 language tag")));
        }
    }
    Ok(langs)
}

fn iri_arg(a: &Map<String, J>, k: &str) -> Result<Option<String>> {
    Ok(string(a, k)?.map(|s| s.trim_start_matches('<').trim_end_matches('>').to_string()))
}

/// The hierarchy level a `hierarchy` request names.
pub fn hierarchy_request_of(a: &Map<String, J>) -> Result<browse::HierarchyRequest> {
    let mut h = browse::HierarchyRequest {
        source_id: string(a, "sourceId")?.map(str::to_string),
        after: iri_arg(a, "after")?,
        ..Default::default()
    };
    if let Some(k) = string(a, "kind")? {
        h.kind = browse::TreeKind::parse(k).ok_or_else(|| {
            bad(format!(
                "unknown kind '{k}': {}",
                browse::TreeKind::ALL.map(|k| k.name()).join(", ")
            ))
        })?;
    }
    h.iri = iri_arg(a, "iri")?;
    h.scheme = iri_arg(a, "scheme")?;
    h.ancestors = boolean(a, "ancestors")?.unwrap_or(false);
    h.deprecated = boolean(a, "deprecated")?.unwrap_or(true);
    h.limit = number(a, "limit", 1, browse::MAX_LIMIT)?.unwrap_or(browse::DEFAULT_LIMIT);
    h.offset = number(a, "offset", 0, usize::MAX)?.unwrap_or(0);
    h.languages = languages_of(a)?;
    Ok(h)
}

/// The entity a `term` request names.
pub fn term_request_of(a: &Map<String, J>) -> Result<browse::TermRequest> {
    let iri = iri_arg(a, "iri")?.ok_or_else(|| bad("iri names the entity"))?;
    let mut t = browse::TermRequest::new(iri);
    t.source_id = string(a, "sourceId")?.map(str::to_string);
    t.mentions =
        number(a, "mentions", 0, browse::MAX_MENTIONS)?.unwrap_or(browse::DEFAULT_MENTIONS);
    t.incoming =
        number(a, "incoming", 0, browse::MAX_INCOMING)?.unwrap_or(browse::DEFAULT_INCOMING);
    t.languages = languages_of(a)?;
    Ok(t)
}

fn name_members(n: &browse::Name) -> Map<String, J> {
    let mut m = Map::new();
    m.insert("iri".into(), json!(n.iri));
    m.insert("label".into(), json!(n.label));
    m.insert("labelLang".into(), json!(n.label_lang));
    m.insert("shortForm".into(), json!(n.short_form));
    m.insert("kinds".into(), json!(n.kinds));
    m.insert("deprecated".into(), json!(n.deprecated));
    m
}

/// The JSON of a hierarchy node: its name and the numbers of its children and parents.
pub fn hierarchy_node(n: &browse::Node) -> J {
    let mut m = name_members(&n.name);
    m.insert("children".into(), json!(n.children));
    m.insert("parents".into(), json!(n.parents));
    if n.equivalence_count > 1 {
        m.insert("equivalenceCount".into(), json!(n.equivalence_count));
    }
    J::Object(m)
}

/// The JSON of a hierarchy level, as `GET /$/ontology/{ds}/hierarchy` answers it.
pub fn hierarchy_body(name: &str, h: &browse::HierarchyRequest, r: &browse::Hierarchy) -> J {
    let next = r.offset + r.children.len();
    let mut j = json!({
        "dataset": name,
        "commit": r.commit,
        "graphs": r.graphs.iter().map(|g| g.as_str()).collect::<Vec<_>>(),
        "imports": r.imports.iter().map(|i| json!({"iri": i.iri, "graph": i.graph})).collect::<Vec<_>>(),
        "warnings": r.warnings,
        "kind": r.kind.name(),
        "node": r.node.as_ref().map(hierarchy_node),
        "children": r.children.iter().map(hierarchy_node).collect::<Vec<_>>(),
        "total": r.total,
        "offset": r.offset,
        "limit": h.limit,
        "next": if next < r.total { json!(next) } else { J::Null },
        "order": if r.sorted { "label" } else { "iri" },
    });
    if let Some(source) = &r.inference_source {
        j["nextAfter"] = json!(r.next_after);
        j["hierarchyBasis"] = json!("directEquivalenceGroups");
        j["inferenceSource"] =
            serde_json::to_value(source).expect("materialization metadata serializes");
    }
    if let Some(from) = r.roots_from {
        j["roots"] = json!(from.name());
        j["deprecatedRoots"] = json!(r.deprecated_roots);
    }
    if let Some(a) = &r.ancestors {
        j["ancestors"] = json!({
            "nodes": a.nodes.iter().map(hierarchy_node).collect::<Vec<_>>(),
            "edges": a.edges.iter().map(|(c, p)| json!([c, p])).collect::<Vec<_>>(),
            "truncated": a.truncated,
        });
    }
    j
}

fn value_json(v: &browse::Value) -> J {
    match v {
        browse::Value::Iri(i) => json!(i),
        browse::Value::Literal(l) => {
            sparkles_owl::json::literal(&sparkles_owl::Literal::from(l.clone()))
        }
    }
}

fn incoming_json(i: &browse::Incoming) -> J {
    json!({
        "property": i.property,
        "count": i.count,
        "more": i.more,
        "subjects": i.subjects,
    })
}

/// The JSON of what the graphs say about one entity, as `GET /$/ontology/{ds}/term`
/// answers it.
pub fn term_body(name: &str, t: &browse::TermPage, r: &Renderer) -> J {
    let axioms = |list: &[(Axiom, u32)]| -> Vec<J> {
        list.iter()
            .map(|(a, g)| axiom_json(a, Some(t.graph_name(*g)), r))
            .collect()
    };
    let mut j = json!({
        "dataset": name,
        "commit": t.commit,
        "graphs": t.graphs.iter().map(|g| g.as_str()).collect::<Vec<_>>(),
        "imports": t.imports.iter().map(|i| json!({"iri": i.iri, "graph": i.graph})).collect::<Vec<_>>(),
        "warnings": t.warnings,
    });
    if let Some(source) = &t.inference_source {
        j["inferenceSource"] =
            serde_json::to_value(source).expect("materialization metadata serializes");
    }
    for (k, v) in name_members(&t.name) {
        j[k] = v;
    }
    j["types"] = json!(t.types);
    j["ontologies"] = J::Array(
        t.ontologies
            .iter()
            .enumerate()
            .map(|(n, o)| json!({"graph": t.graph_name(n as u32), "ontology": o}))
            .collect(),
    );
    j["statements"] = J::Array(
        t.statements
            .iter()
            .map(|s| {
                json!({
                    "property": s.property,
                    "value": value_json(&s.value),
                    "graph": t.graph_name(s.graph),
                    "annotations": s.annotations.iter().map(|(p, v)| json!({"property": p, "value": value_json(v)})).collect::<Vec<_>>(),
                })
            })
            .collect(),
    );
    j["statementsTruncated"] = json!(t.statements_truncated);
    j["xlLabels"] = J::Array(
        t.xl_labels
            .iter()
            .map(|s| {
                json!({
                    "property": s.property,
                    "value": value_json(&s.value),
                    "graph": t.graph_name(s.graph),
                })
            })
            .collect(),
    );
    j["axioms"] = J::Array(axioms(&t.axioms));
    j["mentions"] = json!({
        "axioms": axioms(&t.mentions),
        "total": t.mentions_total,
        "truncated": t.mentions_truncated,
    });
    j["incoming"] = J::Array(t.incoming.iter().map(incoming_json).collect());
    j["usage"] = t.usage.as_ref().map_or(J::Null, incoming_json);
    j["names"] = J::Object(
        t.names
            .iter()
            .map(|(iri, n)| {
                let mut m = name_members(n);
                m.remove("iri");
                (iri.clone(), J::Object(m))
            })
            .collect(),
    );
    j
}

/// The UTF-16 offset of byte `b` of `s`.
fn utf16_at(s: &str, b: usize) -> usize {
    s[..b.min(s.len())].encode_utf16().count()
}

/// The JSON of one entity a search found, which every list of search results shares:
/// `type` is `entity`, so a list that mixes it with other kinds of result, such as the
/// command palette's, tells them apart. The highlight ranges are `[start, end)` pairs in
/// UTF-16 code units of `match.text`, the offsets of JavaScript and Java strings.
pub fn search_hit(h: &search::SearchHit) -> J {
    let m = &h.matched;
    let highlight: Vec<J> = m
        .highlight
        .iter()
        .map(|r| json!([utf16_at(&m.text, r.start), utf16_at(&m.text, r.end)]))
        .collect();
    json!({
        "type": "entity",
        "iri": h.iri,
        "kinds": h.kinds.iter().map(|k| k.name()).collect::<Vec<_>>(),
        "label": h.label,
        "labelLang": h.label_lang,
        "shortForm": h.short_form,
        "deprecated": h.deprecated,
        "match": {
            "field": m.field.name(),
            "property": m.property,
            "text": m.text,
            "lang": m.lang,
            "kind": m.kind.name(),
            "distance": m.distance,
            "tier": m.tier,
            "highlight": highlight,
        },
    })
}

/// The JSON of a search's answer, as `GET /$/ontology/{ds}/search` answers it.
pub fn search_body(name: &str, s: &search::SearchRequest, r: &search::SearchResults) -> J {
    let next = s.offset + r.hits.len();
    let mut body = json!({
        "dataset": name,
        "commit": r.commit,
        "graphs": r.graphs.iter().map(|g| g.as_str()).collect::<Vec<_>>(),
        "imports": r.imports.iter().map(|i| json!({"iri": i.iri, "graph": i.graph})).collect::<Vec<_>>(),
        "warnings": r.warnings,
        "query": s.query,
        "results": r.hits.iter().map(search_hit).collect::<Vec<_>>(),
        "offset": s.offset,
        "limit": s.limit,
        "more": r.more,
        // a page starts below the window's end
        "next": if r.more && next < search::MAX_WINDOW { json!(next) } else { J::Null },
        "index": match r.index {
            search::IndexUse::Current => "current",
            search::IndexUse::Updated => "updated",
            search::IndexUse::Built => "built",
        },
    });
    if r.inferences_requested {
        body["inferences"] =
            inference_json(r.inferences.as_ref(), |n| r.graphs[n as usize].as_str());
    }
    body
}

/// What the answer of a classification lists besides its counts.
#[derive(Clone, Debug, Default)]
pub struct ClassifyQuery {
    /// Missing preserves legacy output. Frame avoids materializing legacy arrays.
    pub projection: Option<ClassifyProjection>,
    /// Frame-projection labels only; not part of semantic result compatibility.
    pub languages: Vec<String>,
    /// a class whose equivalent classes, direct superclasses and subclasses and all
    /// superclasses the answer gives
    pub about: Option<String>,
    /// list the taxonomy's nodes, `limit` from `offset`
    pub nodes: bool,
    /// the most unsatisfiable classes, incomplete classes, excluded axioms and nodes
    /// listed
    pub limit: usize,
    pub offset: usize,
}

fn node_json(t: &sparkles_owl::classify::Taxonomy, i: usize) -> J {
    let n = t.node(i);
    let first = |k: &usize| t.node(*k).classes.first().map(|c| c.as_str().to_string());
    json!({
        "node": i,
        "classes": n.classes.iter().map(|c| c.as_str()).collect::<Vec<_>>(),
        "parents": n.parents,
        "parentClasses": n.parents.iter().filter_map(first).collect::<Vec<_>>(),
        "children": n.children.len(),
    })
}

/// The JSON of a classification, as `POST /$/ontology/{ds}/classify` answers it: the
/// members of the ontology read, whether the ontology is consistent, whether the
/// taxonomy is complete, whether it is the partial answer of a stopped run, the rules
/// the axioms need, the counts, the unsatisfiable classes, the classes a partial answer
/// leaves open and the axioms left out or used in part (at most `q.limit` of each), the
/// times of the run, and on request the nodes, one class and the edit that wrote the
/// taxonomy. `about` a class the taxonomy does not have is `NotFound`.
pub fn classify_body(
    name: &str,
    c: &Classified,
    req: &OntologyRequest,
    r: &Renderer,
    q: &ClassifyQuery,
) -> Result<J> {
    if q.projection == Some(ClassifyProjection::Frame) {
        return frame_body(name, c, req, q);
    }
    let read = c.opened.view();
    let view = ClassificationView {
        read: &read,
        classification: &c.classification,
        excluded: &c.excluded,
        reused: c.reused,
        written: c.written.as_ref(),
    };
    let mut answer = classification_body(name, &view, req, r, q)?;
    answer["classificationSource"] = c.publication.identity();
    answer["resultId"] = json!(c.publication.id);
    Ok(answer)
}

/// A classification and the read it classified, for [`classification_body`].
pub struct ClassificationView<'a> {
    pub read: &'a ReadView<'a>,
    pub classification: &'a sparkles_owl::classify::Classification,
    pub excluded: &'a [sparkles_owl::classify::Excluded],
    pub reused: bool,
    pub written: Option<&'a EditOutcome>,
}

/// [`classify_body`] for the classification `c` describes.
pub fn classification_body(
    name: &str,
    c: &ClassificationView<'_>,
    req: &OntologyRequest,
    r: &Renderer,
    q: &ClassifyQuery,
) -> Result<J> {
    use sparkles_owl::classify::Gap;
    let t = &c.classification.taxonomy;
    let s = &c.classification.stats;
    let mut j = read_json(name, c.read, req);
    let unsat: Vec<&str> = t.unsatisfiable().map(|c| c.as_str()).collect();
    use sparkles_owl::classify::Consistency;
    let cl = c.classification;
    j["consistent"] = json!(cl.consistent);
    j["consistency"] = json!(match cl.consistency {
        Consistency::Consistent => "consistent",
        Consistency::Inconsistent => "inconsistent",
        Consistency::Unknown => "unknown",
    });
    // complete for the whole ontology: nothing left out and the run not stopped, and
    // completeForTaken, as a profile reasoner such as ELK reports, only the second
    j["complete"] = json!(c.excluded.is_empty() && cl.complete);
    j["completeForTaken"] = json!(cl.complete_for_taken);
    j["partial"] = json!(!cl.complete_for_taken);
    j["tier"] = json!(s.tier.as_str());
    j["incompleteCount"] = json!(cl.incomplete.len());
    j["incomplete"] = json!(
        cl.incomplete
            .iter()
            .take(q.limit)
            .map(|c| c.as_str())
            .collect::<Vec<_>>()
    );
    j["reused"] = json!(c.reused);
    j["classes"] = json!(t.classes().count());
    j["nodeCount"] = json!(t.nodes().len());
    j["unsatisfiableCount"] = json!(unsat.len());
    j["unsatisfiable"] = json!(unsat.iter().take(q.limit).collect::<Vec<_>>());
    // the triples that map to no axiom, which no `excluded` entry names: the first of
    // them, as N-Triples terms, and whether `stats.unmapped` counts more
    j["unmappedTriples"] = J::Array(
        cl.unmapped
            .triples
            .iter()
            .map(|t| {
                json!({
                    "subject": t.subject.to_string(),
                    "predicate": t.predicate.to_string(),
                    "object": t.object.to_string(),
                })
            })
            .collect(),
    );
    j["unmappedTruncated"] = json!(cl.unmapped.truncated);
    j["excludedCount"] = json!(c.excluded.len());
    j["excluded"] = J::Array(
        c.excluded
            .iter()
            .take(q.limit)
            .map(|e| {
                let ax = Axiom::new(e.axiom.clone());
                let mut x = json!({
                    "type": ax.axiom_type().name(),
                    "ofn": r.axiom(&ax),
                    "axiom": sparkles_owl::json::axiom(&ax),
                });
                match &e.gap {
                    Gap::Outside { rule, message } => {
                        x["rule"] = json!(rule);
                        x["message"] = json!(message);
                    }
                    Gap::Partial(why) => x["partial"] = json!(why),
                }
                x
            })
            .collect(),
    );
    j["stats"] = json!({
        "incremental": s.incremental,
        "added": s.added,
        "removed": s.removed,
        "cleared": s.cleared,
        "contexts": s.contexts,
        "conclusions": s.conclusions,
        "estimatedBytes": s.memory,
        "threads": s.threads,
        "indexMs": s.index.as_secs_f64() * 1000.0,
        "saturationMs": s.saturation.as_secs_f64() * 1000.0,
        "taxonomyMs": s.taxonomy.as_secs_f64() * 1000.0,
        "coverageMs": s.coverage.as_secs_f64() * 1000.0,
        "coverageOver": s.coverage_over,
        "coverageStopped": s.coverage_stopped,
        "unmapped": s.unmapped,
    });
    if q.nodes {
        let total = t.nodes().len();
        j["nodes"] = J::Array(
            (q.offset.min(total)..total)
                .take(q.limit)
                .map(|i| node_json(t, i))
                .collect(),
        );
        j["offset"] = json!(q.offset);
        if q.offset.saturating_add(q.limit) < total {
            j["next"] = json!(q.offset + q.limit);
        }
    }
    if let Some(about) = &q.about {
        let class = sparkles_owl::Class::new(about.as_str());
        let n = t
            .node_of(&class)
            .ok_or_else(|| Error::NotFound(format!("the taxonomy has no class <{about}>")))?;
        let firsts = |ns: Vec<usize>| -> Vec<String> {
            ns.into_iter()
                .filter_map(|k| t.node(k).classes.first().map(|c| c.as_str().to_string()))
                .collect()
        };
        let mut x = node_json(t, n);
        x["iri"] = json!(about);
        x["unsatisfiable"] = json!(t.is_unsatisfiable(&class));
        x["incomplete"] = json!(cl.incomplete.binary_search(&class).is_ok());
        x["childClasses"] = json!(firsts(t.node(n).children.clone()));
        x["superClasses"] = json!(
            t.ancestors(n)
                .into_iter()
                .flat_map(|k| t.node(k).classes.iter().map(|c| c.as_str().to_string()))
                .collect::<Vec<_>>()
        );
        j["class"] = x;
    }
    if let Some(w) = c.written {
        j["written"] = edit_body(w, r);
    }
    Ok(j)
}

// --------------------------------------------------------- Manchester and DL query ---

/// What `as` names for a parse: a class expression when absent.
pub fn what_of(s: Option<&str>) -> Result<sparkles_owl::manchester::What> {
    use sparkles_owl::manchester::What;
    match s {
        None => Ok(What::ClassExpression),
        Some(s) => What::parse(s).ok_or_else(|| {
            bad(format!(
                "as must be one of {}, not '{s}'",
                What::ALL.map(|w| w.as_str()).join(", ")
            ))
        }),
    }
}

/// The JSON of a parse, as `POST /$/ontology/{ds}/parse` answers it: the value in its
/// JSON form, in functional-style syntax and as the Manchester renderer writes it back,
/// with the members of the ontology read.
pub fn parse_body(
    name: &str,
    o: &Opened,
    req: &OntologyRequest,
    r: &Renderer,
    v: &sparkles_owl::manchester::Vocabulary,
    what: sparkles_owl::manchester::What,
    p: &sparkles_owl::manchester::Parsed,
) -> J {
    use sparkles_owl::manchester::{Parsed, Renderer as Mr};
    let m = Mr::of_vocabulary(v);
    let (ofn, manchester) = match p {
        Parsed::ClassExpression(c) => (r.class_expression(c), Some(m.class_expression(c))),
        Parsed::DataRange(d) => (r.data_range(d), Some(m.data_range(d))),
        Parsed::Individual(i) => (r.individual(i), Some(m.individual(i))),
        Parsed::Literal(l) => (r.literal(l), Some(m.literal(l))),
        Parsed::Axiom(a) => (r.axiom(a), m.axiom(a)),
    };
    let mut j = opened_json(name, o, req);
    j["as"] = json!(what.as_str());
    j["value"] = p.json();
    j["ofn"] = json!(ofn);
    j["manchester"] = json!(manchester);
    j
}

/// The most axioms a `module` request takes a module of.
pub const MAX_MODULE_AXIOMS: usize = 100_000;

/// The module a request asks for: `seed` (an IRI or a list of IRIs), `kind` (`star`, the
/// default, `bot` or `top`), `assertions` (true by default), `annotations` and
/// `maxAxioms`.
pub fn module_request_of(a: &Map<String, J>) -> Result<ModuleRequest> {
    let iri = |s: &str| s.trim_start_matches('<').trim_end_matches('>').to_string();
    let seed: Vec<String> = match a.get("seed") {
        // a list is not split at commas, which an IRI can hold
        Some(J::String(s)) => vec![iri(s)],
        Some(J::Array(v)) => v
            .iter()
            .map(|s| s.as_str().map(iri))
            .collect::<Option<_>>()
            .ok_or_else(|| bad("seed: a list of IRIs"))?,
        _ => return Err(bad("seed: the IRIs of the entities to preserve")),
    };
    let mut m = ModuleRequest {
        seed,
        ..Default::default()
    };
    if let Some(k) = string(a, "kind")? {
        m.kind = ModuleKind::parse(k)
            .ok_or_else(|| bad(format!("kind must be star, bot or top, not '{k}'")))?;
    }
    m.assertions = boolean(a, "assertions")?.unwrap_or(m.assertions);
    m.annotations = boolean(a, "annotations")?.unwrap_or(m.annotations);
    m.max_axioms = number(a, "maxAxioms", 1, MAX_MODULE_AXIOMS)?.unwrap_or(m.max_axioms);
    Ok(m)
}

/// The JSON of an answer with the memory it is charged to, which a caller holds until the
/// response is written.
pub struct Body {
    json: J,
    work: super::classify::Working,
}

impl Body {
    /// Starts the body of an answer about `o` that itself holds `held` bytes.
    fn new(
        name: &str,
        o: &Opened,
        held: u64,
        req: &OntologyRequest,
        opts: &QueryOptions,
    ) -> Result<Body> {
        super::check(opts)?;
        let overlap = o.request_bytes.saturating_add(held);
        let mut memory = crate::reasoning::memory::Memory::query_after(opts, overlap);
        // the names, the imports and the warnings are admitted before they are copied
        memory.grow(read_bytes(name, &o.view(), req))?;
        let json = opened_json(name, o, req);
        let held = tree_bytes(&json);
        memory.cover(held)?;
        memory.shrink_to(held);
        Ok(Body {
            json,
            work: std::sync::Arc::new(parking_lot::Mutex::new(memory)),
        })
    }

    /// A list of `n` rows, each charged as it is added.
    fn rows(
        &self,
        n: usize,
        opts: &QueryOptions,
        mut row: impl FnMut(usize) -> Result<J>,
    ) -> Result<J> {
        self.work.lock().grow((n * size_of::<J>()) as u64)?;
        let mut rows = Vec::with_capacity(n);
        for i in 0..n {
            super::check(opts)?;
            rows.push(row(i)?);
        }
        Ok(J::Array(rows))
    }

    /// `text` as a JSON string.
    fn text(&self, text: &str) -> Result<J> {
        self.work.lock().grow(text.len() as u64)?;
        Ok(J::String(text.to_owned()))
    }

    fn texts(&self, list: &[String], opts: &QueryOptions) -> Result<J> {
        self.work
            .lock()
            .grow((list.len() * size_of::<J>()) as u64)?;
        let mut out = Vec::with_capacity(list.len());
        for (i, s) in list.iter().enumerate() {
            if i & 255 == 0 {
                super::check(opts)?;
            }
            out.push(self.text(s)?);
        }
        Ok(J::Array(out))
    }

    /// The form of [`axiom_json`] without a graph. The most that the forms of the axiom can
    /// take is admitted before they are built, and what they do take stays charged.
    fn axiom(&self, ax: &Axiom, r: &Renderer, opts: &QueryOptions) -> Result<J> {
        let work = &self.work;
        let base = work.lock().bytes();
        let ofn = super::text::axiom(r, ax, opts, work)?;
        // an object takes a node of the map, however few members it has, where the axiom
        // holds one expression
        let most = sparkles_owl::classify::axiom_copy_bytes(&ax.kind)
            .saturating_add(super::locality::annotation_bytes(ax))
            .saturating_mul(16)
            .saturating_add(2 * MAP_NODE);
        work.lock().grow(most as u64)?;
        let axiom = sparkles_owl::json::axiom_controlled(ax, &mut |_| super::check(opts))?;
        // the values move into the row, where `json!` would copy them
        let mut row = Map::new();
        row.insert("type".into(), ax.axiom_type().name().into());
        row.insert("ofn".into(), J::String(ofn));
        row.insert("axiom".into(), axiom);
        let row = J::Object(row);
        let held = base.saturating_add(tree_bytes(&row));
        let mut work = work.lock();
        work.cover(held)?;
        work.shrink_to(held);
        Ok(row)
    }

    /// The JSON alone, for a caller that does not answer a request with it.
    pub fn into_json(self) -> J {
        self.json
    }

    /// The JSON in bytes, written under the controls of `opts` and charged with the values
    /// it is written from.
    pub fn into_bytes(self, opts: &QueryOptions) -> Result<Vec<u8>> {
        let base = self.work.lock().bytes();
        // an escape takes six bytes at most
        let most = tree_bytes(&self.json).saturating_mul(6);
        json_bytes_checked(&self.json, &mut |written| {
            super::check(opts)?;
            // the buffer that the next piece can grow and the old one it is copied from
            let next = 3 * (written + JSON_CHUNK) as u64;
            self.work
                .lock()
                .cover(base.saturating_add(next.min(3 * most)))
        })
    }
}

/// What the smallest map of a JSON object takes, a node with room for eleven members.
const MAP_NODE: usize = 16 + 11 * (size_of::<String>() + size_of::<J>());

/// The estimated bytes that `j` holds beside its own place.
fn tree_bytes(j: &J) -> u64 {
    match j {
        J::Null | J::Bool(_) | J::Number(_) => 32,
        J::String(s) => s.capacity() as u64,
        J::Array(a) => {
            (a.capacity() * size_of::<J>()) as u64 + a.iter().map(tree_bytes).sum::<u64>()
        }
        J::Object(m) => {
            // a full node splits into halves
            let nodes = 1 + m.len() / 5;
            let members = m.iter().map(|(k, v)| k.capacity() as u64 + tree_bytes(v));
            (nodes * MAP_NODE) as u64 + members.sum::<u64>()
        }
    }
}

/// The JSON of a locality module, as `POST /$/ontology/{ds}/module` answers it, under the
/// controls and the memory budget of `opts`. Pass the options the module was extracted
/// with, anchored to one deadline ([`Ontologies::anchored`](super::Ontologies::anchored)).
pub fn module_body(
    name: &str,
    m: &ModuleAnswer,
    req: &OntologyRequest,
    r: &Renderer,
    opts: &QueryOptions,
) -> Result<Body> {
    let mut b = Body::new(name, &m.opened, m.held(), req, opts)?;
    b.json["kind"] = json!(m.kind.name());
    b.json["axioms"] = b.rows(m.axioms.len(), opts, |i| b.axiom(&m.axioms[i], r, opts))?;
    b.json["logicalAxioms"] = json!(m.logical);
    b.json["ontologyAxioms"] = json!(m.total);
    b.json["signature"] = b.texts(&m.signature, opts)?;
    b.json["unknown"] = b.texts(&m.unknown, opts)?;
    b.json["unmapped"] = json!(m.unmapped);
    Ok(b)
}

/// The most shapes a `guards` request takes.
pub const MAX_GUARD_SHAPES: usize = 100_000;

/// The compilation a `guards` request asks for: `severity` (`violation`, the default,
/// `warning` or `info`) and `maxShapes`.
pub fn guard_request_of(a: &Map<String, J>) -> Result<GuardRequest> {
    let mut g = GuardRequest::default();
    if let Some(s) = string(a, "severity")? {
        g.severity = GuardSeverity::parse(s).ok_or_else(|| {
            bad(format!(
                "severity must be violation, warning or info, not '{s}'"
            ))
        })?;
    }
    g.max_shapes = number(a, "maxShapes", 1, MAX_GUARD_SHAPES)?.unwrap_or(g.max_shapes);
    Ok(g)
}

/// The JSON of compiled guards, as `POST /$/ontology/{ds}/guards` answers it, under the
/// controls of `opts` as [`module_body`] writes a module.
pub fn guards_body(
    name: &str,
    g: &GuardAnswer,
    req: &OntologyRequest,
    opts: &QueryOptions,
) -> Result<Body> {
    let mut b = Body::new(name, &g.opened, g.held(), req, opts)?;
    b.json["shapes"] = b.text(&g.turtle)?;
    b.json["shapeCount"] = json!(g.shapes);
    b.json["enforcedAxioms"] = json!(g.enforced);
    b.json["unenforcedAxioms"] = json!(g.unenforced);
    b.json["unenforced"] = b.rows(g.listed.len(), opts, |i| {
        let u = &g.listed[i];
        b.work
            .lock()
            .grow((2 * MAP_NODE + u.axiom.len() + u.reason.len()) as u64)?;
        Ok(json!({"axiom": u.axiom, "reason": u.reason, "partial": u.partial}))
    })?;
    b.json["unmapped"] = json!(g.unmapped);
    Ok(b)
}

/// The JSON of an evaluation of slices over a seed, under the controls of `opts` as
/// [`module_body`] writes a module.
pub fn slices_body(
    name: &str,
    e: &SliceEvaluation,
    req: &OntologyRequest,
    opts: &QueryOptions,
) -> Result<Body> {
    let mut b = Body::new(name, &e.opened, e.held(), req, opts)?;
    b.json["entailments"] = json!(e.entailments);
    b.json["complete"] = json!(e.complete);
    b.json["slices"] = b.rows(e.slices.len(), opts, |i| {
        let s = &e.slices[i];
        b.work.lock().grow(2 * MAP_NODE as u64)?;
        let mut row = json!({
            "name": s.name,
            "axioms": s.axioms,
            "kept": s.kept,
            "lost": s.lost,
            "extra": s.extra,
            "complete": s.complete,
        });
        row["missing"] = b.texts(&s.missing, opts)?;
        Ok(row)
    })?;
    Ok(b)
}

/// The query and the list limit of a `dlQuery` request, with the expression left to
/// [`dl_expression`].
pub fn dl_query_of(a: &Map<String, J>) -> Result<(DlQueryRequest, usize)> {
    let mut q = DlQueryRequest::new(ClassExpression::Class(sparkles_owl::Class::thing()));
    if let Some(s) = string(a, "reasoning")? {
        q.reasoning = DlReasoning::parse(s)
            .ok_or_else(|| bad(format!("reasoning must be auto, el or rl, not '{s}'")))?;
    }
    match a.get("answers") {
        None | Some(J::Null) => {}
        Some(J::String(s)) => {
            q.answers = DlAnswers::none();
            for n in s.split(',').map(str::trim).filter(|n| !n.is_empty()) {
                q.answers.set(n)?;
            }
        }
        Some(J::Array(v)) => {
            q.answers = DlAnswers::none();
            for n in v {
                q.answers
                    .set(n.as_str().ok_or_else(|| bad("answers: a list of names"))?)?;
            }
        }
        Some(_) => return Err(bad("answers: a list of names")),
    }
    q.threads = number(a, "threads", 0, 1024)?.unwrap_or(0);
    q.max_derived = number(a, "maxDerived", 1, usize::MAX)?;
    q.el_only = boolean(a, "elOnly")?.unwrap_or(false);
    let limit = number(a, "limit", 1, MAX_LIMIT)?.unwrap_or(DL_QUERY_LIMIT);
    Ok((q, limit))
}

/// The entries each list of a DL query's answer holds by default.
pub const DL_QUERY_LIMIT: usize = 1000;

/// The expression of a `dlQuery` request read against the open ontology: Manchester
/// text by default, functional-style text with `syntax: "functional"`, or the JSON form.
pub fn dl_expression(
    handle: &super::Ontologies,
    o: &Opened,
    a: &Map<String, J>,
    q: DlQueryRequest,
    prefixes: &[(String, String)],
    opts: &QueryOptions,
) -> Result<DlQueryRequest> {
    dl_expression_with_vocabulary(handle, o, a, q, prefixes, opts).map(|(q, _)| q)
}

/// Like [`dl_expression`], also returning the admitted Manchester vocabulary when
/// Manchester parsing built one so callers can reuse it for rendering while holding its
/// memory credit.
pub fn dl_expression_with_vocabulary(
    handle: &super::Ontologies,
    o: &Opened,
    a: &Map<String, J>,
    mut q: DlQueryRequest,
    prefixes: &[(String, String)],
    opts: &QueryOptions,
) -> Result<(DlQueryRequest, Option<super::dl_query::AdmittedVocabulary>)> {
    let syntax = string(a, "syntax")?.unwrap_or("manchester");
    let mut vocab = None;
    q.expression = match (a.get("expression"), syntax) {
        (None | Some(J::Null), _) => return Err(bad("expression: the class expression to query")),
        (Some(J::String(s)), "manchester") => {
            let (parsed, v) = handle.parse_manchester_with_vocabulary(
                o,
                s,
                sparkles_owl::manchester::What::ClassExpression,
                opts,
            )?;
            vocab = Some(v);
            match parsed {
                sparkles_owl::manchester::Parsed::ClassExpression(c) => c,
                _ => unreachable!("asked for a class expression"),
            }
        }
        (Some(J::String(s)), "functional") => {
            sparkles_owl::ofn_read::parse_class_expression(s, prefixes)
                .map_err(|e| bad(format!("expression: {e}")))?
        }
        (Some(J::String(_)), s) => {
            return Err(bad(format!(
                "syntax must be manchester or functional, not '{s}'"
            )));
        }
        (Some(v @ J::Object(_)), _) => sparkles_owl::json::read_class_expression(v)
            .map_err(|e| bad(format!("expression: {e}")))?,
        (Some(_), _) => {
            return Err(bad(
                "expression: Manchester or functional-style text, or the JSON form",
            ));
        }
    };
    Ok((q, vocab))
}

/// The JSON of a DL query's answer, as `POST /$/ontology/{ds}/dl-query` answers it:
/// the members of the ontology read, the expression in Manchester and functional-style
/// syntax, the reasoning used with its gaps (at most `limit`) and notes, whether the
/// expression is satisfiable and the ontology consistent, and each list asked for (at
/// most `limit` of each) with its count.
pub fn dl_query_body(
    name: &str,
    a: &DlQueryAnswer,
    req: &OntologyRequest,
    r: &Renderer,
    v: &sparkles_owl::manchester::Vocabulary,
    limit: usize,
) -> J {
    let m = sparkles_owl::manchester::Renderer::of_vocabulary(v);
    let mut j = opened_json(name, &a.opened, req);
    j["expression"] = json!({
        "manchester": m.class_expression(&a.expression),
        "ofn": r.class_expression(&a.expression),
        "json": sparkles_owl::json::class_expression(&a.expression),
    });
    let u = &a.reasoning;
    j["reasoning"] = json!({
        "engine": u.engine.as_str(),
        "title": u.engine.title(),
        "why": u.why,
        "elOnly": u.el_only,
        "complete": u.complete,
        "instancesComplete": u.instances_complete,
        "gapCount": u.gaps.len(),
        "gaps": u.gaps.iter().take(limit).map(|g| {
            let mut x = json!({
                "message": g.message,
                "rule": g.rule,
                "partial": g.partial,
            });
            if let Some(ax) = &g.axiom {
                x["type"] = json!(ax.axiom_type().name());
                x["ofn"] = json!(r.axiom(ax));
                x["manchester"] = json!(m.axiom(ax));
                x["axiom"] = sparkles_owl::json::axiom(ax);
            }
            x
        }).collect::<Vec<_>>(),
        "notes": u.notes,
    });
    j["satisfiable"] = json!(a.satisfiable);
    j["consistent"] = json!(a.consistent);
    j["incremental"] = json!(a.incremental);
    j["elapsedMs"] = json!(a.elapsed.as_secs_f64() * 1000.0);
    let mut counts = Map::new();
    let mut list = |k: &str, v: Option<Vec<String>>| {
        if let Some(v) = v {
            counts.insert(k.to_string(), json!(v.len()));
            j[k] = json!(v.into_iter().take(limit).collect::<Vec<_>>());
        }
    };
    let iris = |v: &Option<Vec<sparkles_owl::Class>>| {
        v.as_ref()
            .map(|v| v.iter().map(|c| c.as_str().to_string()).collect::<Vec<_>>())
    };
    list("equivalents", iris(&a.equivalents));
    list("superclasses", iris(&a.superclasses));
    list("directSuperclasses", iris(&a.direct_superclasses));
    list("subclasses", iris(&a.subclasses));
    list("directSubclasses", iris(&a.direct_subclasses));
    list(
        "instances",
        a.instances.as_ref().map(|v| {
            v.iter()
                .map(|i| match i {
                    Individual::Named(n) => n.as_str().to_string(),
                    Individual::Anonymous(b) => format!("_:{}", b.label()),
                })
                .collect()
        }),
    );
    j["counts"] = J::Object(counts);
    j
}

/// The individuals read's bounded page and membership lookup.
pub fn individuals_request_of(a: &Map<String, J>) -> Result<browse::IndividualsRequest> {
    let q = browse::IndividualsRequest {
        source_id: string(a, "sourceId")?.map(str::to_string),
        class: iri_arg(a, "type")?,
        untyped: boolean(a, "untyped")?.unwrap_or(false),
        iri: iri_arg(a, "iri")?,
        after: string(a, "after")?.map(str::to_string),
        limit: number(a, "limit", 1, browse::MAX_LIMIT)?.unwrap_or(browse::DEFAULT_LIMIT),
        languages: languages_of(a)?,
    };
    q.validate()?;
    Ok(q)
}

/// The JSON page of named individuals or their type buckets.
pub fn individuals_body(name: &str, r: &browse::Individuals) -> J {
    let mut body = json!({
        "dataset": name, "commit": r.commit, "order": "iri",
        "groups": r.groups.iter().map(|g| json!({"type": g.class.as_ref().map(name_members), "total": g.total})).collect::<Vec<_>>(),
        "individuals": r.individuals.iter().map(|n| {
            let mut m = name_members(&n.name);
            m.insert("types".into(), json!(n.types.iter().map(name_members).collect::<Vec<_>>()));
            J::Object(m)
        }).collect::<Vec<_>>(),
        "total": r.total, "next": r.next, "warnings": r.warnings,
    });
    if let Some(source) = &r.inference_source {
        body["typeBasis"] = json!("materializedNamedTypes");
        body["inferenceSource"] =
            serde_json::to_value(source).expect("materialization metadata serializes");
    }
    body
}

/// A bounded explicit frame projection, separate from legacy full taxonomy output.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClassifyProjection {
    Frame,
}
pub fn projection_of(value: Option<&str>) -> Result<Option<ClassifyProjection>> {
    match value {
        None => Ok(None),
        Some("frame") => Ok(Some(ClassifyProjection::Frame)),
        Some(_) => Err(bad("projection must be frame or absent")),
    }
}
impl ClassifyQuery {
    /// Harmless adapter defaults (false nodes, zero/null offset, null target) stay
    /// compatible. Effective computing/output conflicts fail before any admission.
    pub fn validate_projection(&self, writes: bool, ofn: bool, has_language: bool) -> Result<()> {
        if self.projection.is_none() {
            if has_language {
                return Err(bad("lang requires projection=frame"));
            }
            return Ok(());
        }
        if self.nodes || self.offset != 0 || writes || ofn {
            return Err(bad(
                "frame projection does not take nodes=true, a nonzero offset, target or OFN output",
            ));
        }
        if !(1..=1000).contains(&self.limit) {
            return Err(bad("frame projection limit must be from 1 to 1000"));
        }
        let iri = self
            .about
            .as_deref()
            .ok_or_else(|| bad("frame projection requires about"))?;
        oxrdf::NamedNode::new(iri).map_err(|_| bad("about must be an absolute named IRI"))?;
        Ok(())
    }
}

/// Whether the arguments of an `axioms` or `entity` read select the kept
/// classification (`classification: "kept"`), which is the only value. `elOnly` and
/// `resultId` select a kept result and need it.
pub fn kept_selected(a: &Map<String, J>) -> Result<bool> {
    match string(a, "classification")? {
        None => {
            if let Some(k) = ["elOnly", "resultId"].iter().find(|k| a.contains_key(**k)) {
                return Err(bad(format!("{k} needs classification=kept")));
            }
            Ok(false)
        }
        Some("kept") => {
            if a.get("inferences").is_some_and(|v| v != &J::Bool(false)) {
                return Err(bad(
                    "classification=kept reads the kept classification of the asserted axioms: leave out 'inferences'",
                ));
            }
            Ok(true)
        }
        Some(v) => Err(bad(format!("classification must be kept, not '{v}'"))),
    }
}
fn result_id_of(a: &Map<String, J>) -> Result<Option<uuid::Uuid>> {
    string(a, "resultId")?
        .map(|s| {
            let id =
                uuid::Uuid::parse_str(s).map_err(|_| bad("resultId must be a canonical UUID"))?;
            if id.to_string() != s {
                return Err(bad("resultId must be a canonical UUID"));
            }
            Ok(id)
        })
        .transpose()
}
/// The kept-classification listing of an `axioms` read with `classification: "kept"`.
pub fn kept_axiom_query_of(a: &Map<String, J>) -> Result<super::kept::KeptAxiomQuery> {
    if boolean(a, "assertions")?.unwrap_or(false) {
        return Err(bad(
            "classification=kept lists inferred class axioms: leave out 'assertions'",
        ));
    }
    Ok(super::kept::KeptAxiomQuery {
        types: string(a, "type")?.map(parse_axiom_types).transpose()?,
        about: iri_arg(a, "about")?,
        offset: number(a, "offset", 0, usize::MAX)?.unwrap_or(0),
        limit: number(a, "limit", 1, 1000)?.unwrap_or(DEFAULT_LIMIT),
        result_id: result_id_of(a)?,
        assertions: false,
        el_only: boolean(a, "elOnly")?.unwrap_or(false),
    })
}
/// The kept-classification read of an `entity` read with `classification: "kept"`.
pub fn kept_entity_query_of(
    a: &Map<String, J>,
    q: &EntityQuery,
) -> Result<Option<super::kept::KeptEntityQuery>> {
    if !kept_selected(a)? {
        return Ok(None);
    }
    if q.limit > 1000 {
        return Err(bad("classification=kept takes a limit from 1 to 1000"));
    }
    Ok(Some(super::kept::KeptEntityQuery {
        iri: q.iri.clone(),
        limit: q.limit,
        result_id: result_id_of(a)?,
        languages: languages_of(a)?,
        assertions: false,
        el_only: boolean(a, "elOnly")?.unwrap_or(false),
    }))
}
/// The `classification` member of an entity read: the selection's status, result and
/// outcome, the class's status, and the first page of its direct parents, direct
/// children and equivalent named classes, which are null unless the class is present
/// in an available result.
pub fn kept_entity_json(e: &super::kept::KeptEntityRead) -> Result<J> {
    let mut v =
        serde_json::to_value(&e.read).map_err(|e| bad(format!("kept classification: {e}")))?;
    if let J::Object(m) = &mut v {
        m.remove("page");
    }
    v["source"] = json!("keptClassification");
    v["covers"] = json!(["namedClass"]);
    let page = |p: &Option<super::kept::Page>| -> Result<J> {
        serde_json::to_value(p).map_err(|e| bad(format!("kept classification: {e}")))
    };
    v["parents"] = page(&e.parents)?;
    v["children"] = page(&e.children)?;
    v["equivalents"] = page(&e.equivalents)?;
    Ok(v)
}
/// The JSON of a kept-classification axiom listing. `axioms` and `total` are null
/// unless the status is available, and `entity` is the status of an `about` class. The
/// rendering of each row polls `opts`, so that a stop ends even a page whose one
/// equivalence names every class of an inconsistent ontology. Pass the options the
/// listing read with, anchored to one deadline ([`Ontologies::anchored`](super::Ontologies::anchored)).
pub fn kept_axioms_body(
    name: &str,
    k: &super::kept::KeptAxioms,
    r: &Renderer,
    opts: &QueryOptions,
) -> Result<J> {
    let mut v =
        serde_json::to_value(&k.read).map_err(|e| bad(format!("kept classification: {e}")))?;
    if let J::Object(m) = &mut v {
        m.remove("page");
    }
    v["dataset"] = json!(name);
    v["source"] = json!("keptClassification");
    let mut work = 0usize;
    let mut tick = |_: usize| super::kept::poll(opts, &mut work);
    v["axioms"] = match &k.axioms {
        Some(list) => {
            let mut rows = Vec::with_capacity(list.len());
            for ax in list {
                // the form of `axiom_json` without a graph
                let ofn = r.axiom_controlled(ax, &mut tick)?;
                let axiom = sparkles_owl::json::axiom_controlled(ax, &mut tick)?;
                // the rendered values move into the row: `json!` would copy them again
                // without polling
                let mut row = Map::with_capacity(3);
                row.insert("type".into(), J::String(ax.axiom_type().name().into()));
                row.insert("ofn".into(), J::String(ofn));
                row.insert("axiom".into(), axiom);
                rows.push(J::Object(row));
            }
            J::Array(rows)
        }
        None => J::Null,
    };
    v["total"] = json!(k.total);
    v["offset"] = json!(k.offset);
    v["limit"] = json!(k.limit);
    v["next"] = json!(k.next_offset);
    Ok(v)
}
/// `j` serialized as JSON, byte for byte as [`serde_json::to_vec`] writes it, checking
/// `opts` after every [`JSON_CHUNK`] bytes of output. The writer splits every incoming
/// fragment at the remaining byte budget, and each string is escaped in pieces of at
/// most `JSON_CHUNK` bytes, so the interval between two checks never exceeds
/// `JSON_CHUNK` bytes.
pub fn json_bytes_controlled(j: &J, opts: &QueryOptions) -> Result<Vec<u8>> {
    json_bytes_checked(j, &mut |_| super::check(opts))
}

/// The most bytes of one string that [`json_bytes_controlled`] scans, escapes and writes
/// at once.
pub(crate) const JSON_CHUNK: usize = 64 << 10;

/// [`json_bytes_controlled`] with `check`, which is passed the bytes written so far.
pub(crate) fn json_bytes_checked(
    j: &J,
    check: &mut dyn FnMut(usize) -> Result<()>,
) -> Result<Vec<u8>> {
    use std::io::Write;
    struct Controlled<'a> {
        out: Vec<u8>,
        check: &'a mut dyn FnMut(usize) -> Result<()>,
        since: usize,
        stopped: Option<Error>,
    }
    impl Controlled<'_> {
        fn poll(&mut self) -> std::io::Result<()> {
            self.since = 0;
            if let Err(e) = (self.check)(self.out.len()) {
                self.stopped = Some(e);
                return Err(std::io::Error::other("stopped"));
            }
            Ok(())
        }
    }
    impl std::io::Write for Controlled<'_> {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            let mut rest = b;
            while !rest.is_empty() {
                let budget = JSON_CHUNK - self.since;
                let n = rest.len().min(budget);
                self.out.extend_from_slice(&rest[..n]);
                self.since += n;
                if self.since >= JSON_CHUNK {
                    self.poll()?;
                }
                rest = &rest[n..];
            }
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    /// The compact formatter without the quotes around a string, so that a string's
    /// contents are escaped in chunks between one pair of quotes.
    struct Contents;
    impl serde_json::ser::Formatter for Contents {
        fn begin_string<W: ?Sized + std::io::Write>(&mut self, _: &mut W) -> std::io::Result<()> {
            Ok(())
        }
        fn end_string<W: ?Sized + std::io::Write>(&mut self, _: &mut W) -> std::io::Result<()> {
            Ok(())
        }
    }
    // a string is escaped one character at a time, so escaping it in pieces split at
    // character boundaries writes the bytes that escaping it whole does
    fn string(s: &str, w: &mut Controlled<'_>) -> std::io::Result<()> {
        w.write_all(b"\"")?;
        let mut rest = s;
        while !rest.is_empty() {
            let mut end = rest.len().min(JSON_CHUNK);
            while !rest.is_char_boundary(end) {
                end -= 1;
            }
            let (piece, tail) = rest.split_at(end);
            serde::Serialize::serialize(
                piece,
                &mut serde_json::Serializer::with_formatter(&mut *w, Contents),
            )
            .map_err(std::io::Error::other)?;
            rest = tail;
            // a piece that ends before a multi-byte character, or holds escapes, can
            // leave the output count short of a check
            if !rest.is_empty() && w.since != 0 {
                w.poll()?;
            }
        }
        w.write_all(b"\"")
    }
    fn value(j: &J, w: &mut Controlled<'_>) -> std::io::Result<()> {
        match j {
            J::Null | J::Bool(_) | J::Number(_) => {
                serde_json::to_writer(&mut *w, j).map_err(std::io::Error::other)
            }
            J::String(s) => string(s, w),
            J::Array(a) => {
                w.write_all(b"[")?;
                for (i, x) in a.iter().enumerate() {
                    if i > 0 {
                        w.write_all(b",")?;
                    }
                    value(x, w)?;
                }
                w.write_all(b"]")
            }
            J::Object(m) => {
                w.write_all(b"{")?;
                for (i, (k, x)) in m.iter().enumerate() {
                    if i > 0 {
                        w.write_all(b",")?;
                    }
                    string(k, w)?;
                    w.write_all(b":")?;
                    value(x, w)?;
                }
                w.write_all(b"}")
            }
        }
    }
    check(0)?;
    let mut w = Controlled {
        out: Vec::new(),
        check,
        since: 0,
        stopped: None,
    };
    match value(j, &mut w) {
        Ok(()) => Ok(w.out),
        Err(e) => Err(w
            .stopped
            .take()
            .unwrap_or_else(|| bad(format!("JSON: {e}")))),
    }
}
pub fn kept_query_of(a: &Map<String, J>) -> Result<super::kept::KeptQuery> {
    use super::kept::{KeptQuery, Part};
    if a.contains_key("inferences") {
        return Err(bad("keptClassification does not take inferences"));
    }
    let part = match string(a, "part")?.unwrap_or("status") {
        "status" => Part::Status,
        "parents" => Part::Parents,
        "children" => Part::Children,
        "roots" => Part::Roots,
        "equivalents" => Part::Equivalents,
        "sources" => Part::Sources,
        "excluded" => Part::Excluded,
        "objectRoots" => Part::ObjectRoots,
        "objectParents" => Part::ObjectParents,
        "objectChildren" => Part::ObjectChildren,
        "objectEquivalents" => Part::ObjectEquivalents,
        "dataRoots" => Part::DataRoots,
        "dataParents" => Part::DataParents,
        "dataChildren" => Part::DataChildren,
        "dataEquivalents" => Part::DataEquivalents,
        "typeRoots" => Part::TypeRoots,
        "types" => Part::Types,
        "members" => Part::Members,
        _ => {
            return Err(bad(
                "part must be status, roots, parents, children, equivalents, sources, excluded, \
                 objectRoots, objectParents, objectChildren, objectEquivalents, dataRoots, \
                 dataParents, dataChildren, dataEquivalents, types or members",
            ));
        }
    };
    let result_id = result_id_of(a)?;
    Ok(KeptQuery {
        part,
        about: iri_arg(a, "about")?,
        offset: number(a, "offset", 0, usize::MAX)?.unwrap_or(0),
        limit: number(a, "limit", 1, 1000)?.unwrap_or(100),
        result_id,
        languages: languages_of(a)?,
        assertions: boolean(a, "assertions")?.unwrap_or(false),
        el_only: boolean(a, "elOnly")?.unwrap_or(false),
    })
}
pub fn kept_body(name: &str, answer: &super::kept::KeptRead) -> Result<J> {
    let mut value =
        serde_json::to_value(answer).map_err(|e| bad(format!("kept classification: {e}")))?;
    value["dataset"] = json!(name);
    Ok(value)
}

fn frame_body(name: &str, c: &Classified, req: &OntologyRequest, q: &ClassifyQuery) -> Result<J> {
    use super::kept::{KeptQuery, Part};
    q.validate_projection(c.written.is_some(), false, !q.languages.is_empty())?;
    let about = q.about.as_ref().expect("validated frame about");
    let h = c.opened.snapshot.clone();
    let prepared = c.opened.inner.prepared.as_ref();
    let handle = &c.publication;
    // Query names through the exact already authorized snapshot. This never widens
    // an isolated view or enters the shared cache to fetch its labels.
    let mut query = KeptQuery {
        about: Some(about.clone()),
        part: Part::Parents,
        limit: q.limit,
        languages: q.languages.clone(),
        assertions: handle.source.assertions,
        el_only: handle.source.el_only,
        ..Default::default()
    };
    let parents = super::Ontologies::kept_page(req, &query, &h, handle, &c.read_options, prepared)?;
    query.part = Part::Equivalents;
    let equivalents =
        super::Ontologies::kept_page(req, &query, &h, handle, &c.read_options, prepared)?;
    let kept = c.retained;
    query.part = Part::Excluded;
    query.about = None;
    let exclusions =
        super::Ontologies::kept_page(req, &query, &h, handle, &c.read_options, prepared)?;
    let project = |page: super::kept::Page| json!({"total":page.total,"limit":q.limit,"truncated":page.next_offset.is_some(),"items":page.items});
    let mut source_samples = Vec::new();
    for i in 0..q.limit.min(handle.source.source_count()) {
        super::check(&c.read_options)?;
        #[cfg(test)]
        super::kept::diagnostic::visit(super::kept::diagnostic::Visit::Source);
        source_samples.push(handle.source.source_row(i).expect("source ordinal"));
    }
    let class = sparkles_owl::Class::new(about.as_str());
    let incomplete = handle
        .classification
        .incomplete
        .binary_search(&class)
        .is_ok();
    Ok(
        json!({"dataset":name,"commit":h.commit,"classificationSource":handle.identity(),"frame":{
            "iri":about,"result":handle.metadata(),"outcome":handle.outcome(),
            "unsatisfiable":handle.classification.taxonomy.is_unsatisfiable(&class),
            "incomplete":incomplete,
            "parents":project(parents),"equivalents":project(equivalents),"excluded":project(exclusions),
            "sources":{"items":source_samples,"total":handle.source.source_count(),"truncated":handle.source.source_count()>q.limit},
            "retention":{"kept":kept,"resultId":if kept { Some(handle.id) } else { None::<uuid::Uuid> }}
        }}),
    )
}

/// Decode selector objects at raw JSON boundaries, before duplicate singleton keys
/// disappear into a map. Legacy requests without a projection keep their old value
/// normalization. Structured callers already have unique object keys.
pub fn decode_arguments(op: &str, bytes: &[u8]) -> Result<J> {
    if matches!(op, "classify" | "keptClassification") {
        decode_argument_object(bytes, op == "keptClassification", op == "classify")
    } else if matches!(op, "axioms" | "entity") {
        // a read that names the kept classification takes each selector once, and the
        // asserted reads keep their legacy decoding, null included
        let v: J = serde_json::from_slice(bytes)
            .map_err(|e| bad(format!("invalid ontology JSON: {e}")))?;
        if v.get("classification").is_some() {
            decode_argument_object(bytes, true, false)
        } else {
            Ok(v)
        }
    } else {
        // Unrelated legacy operations accept null as an empty argument object.
        serde_json::from_slice(bytes).map_err(|e| bad(format!("invalid ontology JSON: {e}")))
    }
}
/// Duplicate-sensitive selectors when the projection is supplied outside the body.
pub fn decode_strict_arguments(bytes: &[u8]) -> Result<J> {
    decode_argument_object(bytes, true, true)
}
fn decode_argument_object(
    bytes: &[u8],
    force_strict: bool,
    projection_sensitive: bool,
) -> Result<J> {
    use serde::de::{MapAccess, Visitor};
    struct Args {
        value: Map<String, J>,
        duplicate: Option<String>,
    }
    impl<'de> serde::Deserialize<'de> for Args {
        fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
            struct V;
            impl<'de> Visitor<'de> for V {
                type Value = Args;
                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("an ontology argument object")
                }
                fn visit_map<M: MapAccess<'de>>(
                    self,
                    mut map: M,
                ) -> std::result::Result<Args, M::Error> {
                    let mut value = Map::new();
                    let mut duplicate = None;
                    while let Some(key) = map.next_key::<String>()? {
                        let v = map.next_value::<J>()?;
                        if value.insert(key.clone(), v).is_some() {
                            duplicate = Some(key);
                        }
                    }
                    Ok(Args { value, duplicate })
                }
            }
            d.deserialize_any(V)
        }
    }
    let args: Args =
        serde_json::from_slice(bytes).map_err(|e| bad(format!("invalid ontology JSON: {e}")))?;
    if (force_strict || (projection_sensitive && args.value.contains_key("projection")))
        && let Some(key) = args.duplicate
    {
        return Err(bad(format!("duplicate selector '{key}'")));
    }
    Ok(J::Object(args.value))
}

#[cfg(test)]
#[path = "wire_tests.rs"]
mod tests;

/// A lossless whole-document Manchester parse and strict reformat.
pub fn document_body(text: &str, opts: &QueryOptions) -> Result<J> {
    document_bounded(text, opts, 16 << 20)
}

/// Count the escaped response without allocating another copy. Capture
/// only the Manchester stream, which has no per-axiom wire representation.
struct DocumentOutput<'a> {
    opts: &'a QueryOptions,
    remaining: usize,
    capture: Option<Vec<u8>>,
}

impl std::io::Write for DocumentOutput<'_> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        super::check(self.opts).map_err(std::io::Error::other)?;
        self.remaining = self.remaining.checked_sub(bytes.len()).ok_or_else(|| {
            std::io::Error::other("Manchester document response exceeds its byte budget")
        })?;
        if let Some(out) = &mut self.capture {
            out.extend_from_slice(bytes);
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn document_bounded(text: &str, opts: &QueryOptions, limit: usize) -> Result<J> {
    super::check(opts)?;
    if text.len() > 1 << 20 {
        return Err(bad("Manchester documents are limited to 1 MiB"));
    }
    let mut memory = crate::reasoning::memory::Memory::query(opts);
    let expanded = memory
        .remaining()
        .map_or(4 << 20, |n| (n / 12).min(4 << 20) as usize);
    // Lexer, expanded tree and the formatter's frame maps coexist.
    memory.grow((expanded * 8) as u64)?;
    let active = || super::check(opts).is_ok();
    let parsed = sparkles_owl::manchester::parse_document_checked(text, expanded, &active);
    super::check(opts)?;
    let doc = parsed.map_err(|e| bad(e.to_string()))?;
    // Never turn a short absolute IRI into an arbitrarily long alias.
    // Prefixes are optional in both canonical syntaxes.
    let renderer = Renderer::new(
        doc.prefixes
            .into_iter()
            .filter(|(p, ns)| p.len() <= ns.len()),
    );
    let mut out = DocumentOutput {
        opts,
        remaining: limit,
        capture: Some(Vec::new()),
    };
    let result = sparkles_owl::manchester::write_document_checked(
        &mut out,
        &renderer,
        &doc.header,
        &doc.axioms,
        sparkles_owl::WriteOptions { strict: true },
        &active,
    );
    super::check(opts)?;
    result.map_err(|e| bad(e.to_string()))?;
    let formatted =
        String::from_utf8(out.capture.take().unwrap()).map_err(|e| bad(e.to_string()))?;
    // Reuse the bounded OFN of each JSON row in the whole document.
    let mut ofn = sparkles_owl::ofn::document(&renderer, &doc.header, std::iter::empty());
    let mut body = json!({"as":"document", "axioms":[], "ofn":ofn,
        "header":header_json(&doc.header, &renderer)});
    body["manchester"] = formatted.into();
    out.remaining = limit;
    let charge = |out: &mut DocumentOutput<'_>, value: &J| -> Result<()> {
        let result = serde_json::to_writer(out, value);
        super::check(opts)?;
        result.map_err(|e| bad(e.to_string()))
    };
    charge(&mut out, &body)?;
    memory.grow((limit - out.remaining) as u64 * 2)?;
    ofn.truncate(ofn.len() - 2);
    let mut rows = Vec::new();
    for ax in &doc.axioms {
        super::check(opts)?;
        let before = out.remaining;
        let row = axiom_json_bounded(ax, None, &renderer, before)
            .ok_or_else(|| bad("Manchester document response exceeds its byte budget"))?;
        charge(&mut out, &row)?;
        // The two quotes of the OFN string cover the escaped newline.
        charge(&mut out, &row["ofn"])?;
        if !rows.is_empty() {
            out.remaining = out
                .remaining
                .checked_sub(1)
                .ok_or_else(|| bad("Manchester document response exceeds its byte budget"))?;
        }
        memory.grow(512 + (before - out.remaining) as u64 * 3)?;
        ofn.push_str(row["ofn"].as_str().unwrap());
        ofn.push('\n');
        rows.push(row);
    }
    ofn.push_str(")\n");
    body["ofn"] = ofn.into();
    body["axioms"] = J::Array(rows);
    super::check(opts)?;
    Ok(body)
}

/// The diagram retains typed, isolated declarations as well as edge endpoints.
/// Stop at a complete axiom boundary and report truncation to the canvas.
pub fn diagram_body(
    name: &str,
    o: &Opened,
    req: &OntologyRequest,
    opts: &QueryOptions,
) -> Result<J> {
    use AxiomKind as A;
    use ClassExpression as C;
    use std::collections::BTreeMap;
    let mut body = opened_json(name, o, req);
    let mut nodes = BTreeMap::<&str, BTreeSet<&str>>::new();
    let mut edges = Vec::new();
    let mut truncated = false;
    let mut memory = crate::reasoning::memory::Memory::query_after(opts, o.request_bytes);
    for ax in o.ontology.axiom_set() {
        super::check(opts)?;
        if nodes.len() + 2 > MAX_LIMIT || edges.len() >= MAX_LIMIT {
            truncated = true;
            break;
        }
        let mut node = |iri, kind| {
            nodes.entry(iri).or_default().insert(kind);
        };
        let mut count = None;
        let mut data = None;
        let mut datatype = false;
        let (source, target, label, property) = match &ax.kind {
            A::Declaration(e) if e.kind() != EntityKind::NamedIndividual => {
                memory.grow(512 + 4 * e.iri().as_str().len() as u64)?;
                node(e.iri().as_str(), e.kind().name());
                continue;
            }
            A::SubClassOf(C::Class(a), C::Class(b)) => (a.as_str(), b.as_str(), "subClassOf", None),
            A::EquivalentClasses(cs) if cs.len() == 2 => {
                let (Some(C::Class(a)), Some(C::Class(b))) = (cs.first(), cs.last()) else {
                    continue;
                };
                (a.as_str(), b.as_str(), "equivalent", None)
            }
            A::SubClassOf(
                C::Class(a),
                rhs @ (C::ObjectMinCardinality(n, p, b)
                | C::ObjectMaxCardinality(n, p, b)
                | C::ObjectExactCardinality(n, p, b)),
            ) => {
                let target = match b.as_deref() {
                    Some(C::Class(c)) => c.as_str(),
                    None => sparkles_owl::vocab::OWL_THING,
                    _ => continue,
                };
                count = Some(*n);
                let kind = match rhs {
                    C::ObjectMinCardinality(..) => "min",
                    C::ObjectMaxCardinality(..) => "max",
                    _ => "exactly",
                };
                (a.as_str(), target, kind, Some(p))
            }
            A::FunctionalObjectProperty(p) => {
                count = Some(1);
                (
                    p.named().as_str(),
                    sparkles_owl::vocab::OWL_THING,
                    "functional",
                    Some(p),
                )
            }
            A::FunctionalDataProperty(p) => {
                count = Some(1);
                data = Some(p.as_str());
                datatype = true;
                (
                    p.as_str(),
                    "http://www.w3.org/2000/01/rdf-schema#Literal",
                    "functional",
                    None,
                )
            }
            A::DataPropertyDomain(p, C::Class(c)) => {
                data = Some(p.as_str());
                (p.as_str(), c.as_str(), "domain", None)
            }
            A::DataPropertyRange(p, sparkles_owl::DataRange::Datatype(d)) => {
                data = Some(p.as_str());
                datatype = true;
                (p.as_str(), d.as_str(), "range", None)
            }
            A::SubClassOf(
                C::Class(a),
                C::ObjectSomeValuesFrom(p, b) | C::ObjectAllValuesFrom(p, b),
            ) => {
                let C::Class(b) = b.as_ref() else { continue };
                let some = matches!(&ax.kind, A::SubClassOf(_, C::ObjectSomeValuesFrom(..)));
                (
                    a.as_str(),
                    b.as_str(),
                    if some { "some" } else { "only" },
                    Some(p),
                )
            }
            A::ObjectPropertyDomain(p, C::Class(c)) | A::ObjectPropertyRange(p, C::Class(c)) => {
                let domain = matches!(ax.kind, A::ObjectPropertyDomain(..));
                (
                    p.named().as_str(),
                    c.as_str(),
                    if domain { "domain" } else { "range" },
                    Some(p),
                )
            }
            _ => continue,
        };
        let prop = data.or_else(|| property.map(|p| p.named().as_str()));
        memory.grow(3072 + 8 * (source.len() + target.len() + prop.map_or(0, str::len)) as u64)?;
        node(
            source,
            if data.is_some() {
                "DataProperty"
            } else if matches!(label, "range" | "domain" | "functional") {
                "ObjectProperty"
            } else {
                "Class"
            },
        );
        node(target, if datatype { "Datatype" } else { "Class" });
        edges.push(
            json!({"source":source,"target":target,"kind":label,"property":prop,"count":count,
            "inverse":matches!(property,Some(ObjectPropertyExpression::InverseOf(_)))}),
        );
    }
    body["view"] = json!("diagram");
    body["nodes"] = J::Array(
        nodes
            .into_iter()
            .map(|(iri, kinds)| json!({"iri":iri,"kinds":kinds}))
            .collect(),
    );
    body["edges"] = J::Array(edges);
    body["truncated"] = truncated.into();
    Ok(body)
}

impl super::Ontologies {
    /// Render a checked support in both editor syntaxes.
    pub fn justification_body(
        &self,
        name: &str,
        req: &OntologyRequest,
        goal: &Axiom,
        assertions: bool,
        opts: &QueryOptions,
    ) -> Result<J> {
        let (o, support) = self.justify_axiom(req, goal, assertions, opts)?;
        let mut j = opened_json(name, &o, req);
        let r = renderer(&self.ds);
        let m = sparkles_owl::manchester::Renderer::new(self.ds.prefixes());
        j["goal"] = axiom_json(goal, None, &r);
        j["support"] = J::Array(
            support
                .iter()
                .map(|a| {
                    let mut row = axiom_json(a, None, &r);
                    row["manchester"] = json!(m.axiom(a));
                    row
                })
                .collect(),
        );
        Ok(j)
    }

    /// Compare each changed clause with the opposite, pinned classification.
    /// A missing consequence of an incomplete run carries no verdict.
    pub fn semantic_diff(
        &self,
        req: &OntologyRequest,
        body: &mut J,
        diff: &OntologyDiff,
        limit: usize,
        opts: &QueryOptions,
    ) -> Result<()> {
        self.semantic_diff_from((self, opts), req, body, diff, limit, opts)
    }

    /// Render a branch comparison with the same two handles and access policies
    /// used for the asserted diff. Commit numbers are local to their branches.
    pub fn semantic_diff_from(
        &self,
        source: (&super::Ontologies, &QueryOptions),
        req: &OntologyRequest,
        body: &mut J,
        diff: &OntologyDiff,
        limit: usize,
        opts: &QueryOptions,
    ) -> Result<()> {
        let classify = |handle: &super::Ontologies, opts: &QueryOptions, commit| {
            let at = OntologyRequest {
                at: Some(At::Commit(commit)),
                ..req.clone()
            };
            handle.classify(
                &at,
                &ClassifyRequest {
                    assertions: body["assertions"] == true,
                    ..Default::default()
                },
                opts,
            )
        };
        let before = classify(source.0, source.1, diff.from)?;
        let after = classify(self, opts, diff.to)?;
        let mut hierarchy = json!({});
        for (side, changes, own, other, handle, opts) in [
            ("added", &diff.added, &after, &before, self, opts),
            (
                "removed",
                &diff.removed,
                &before,
                &after,
                source.0,
                source.1,
            ),
        ] {
            let mine = &own.classification.taxonomy;
            let theirs = &other.classification.taxonomy;
            let vocab = handle.vocabulary_admitted(&own.opened, opts)?;
            let m = sparkles_owl::manchester::Renderer::of_vocabulary(&vocab);
            for (index, change) in changes.iter().take(limit).enumerate() {
                super::check(opts)?;
                let row = &mut body[side][index];
                row["manchester"] = json!(m.axiom(&change.axiom));
                let goal = &change.axiom.kind;
                row["effect"] = json!(if !other.classification.consistent {
                    "unknown"
                } else if other.opened.ontology.contains(&change.axiom) {
                    "ineffectual"
                } else {
                    match sparkles_owl::transform::hierarchy_entails(theirs, goal) {
                        Some(true) => "ineffectual",
                        Some(false) if other.complete() => "effectual",
                        _ => "unknown",
                    }
                });
            }
            let mut rows = Vec::new();
            let mut more = false;
            'nodes: for n in mine.nodes() {
                super::check(opts)?;
                let Some(a) = n.classes.first() else { continue };
                for (kind, b) in n.classes.iter().skip(1).map(|b| ("equivalent", b)).chain(
                    n.parents
                        .iter()
                        .filter_map(|&i| mine.node(i).classes.first().map(|b| ("subClassOf", b))),
                ) {
                    if theirs.is_subclass(a, b)
                        && (kind != "equivalent" || theirs.is_subclass(b, a))
                    {
                        continue;
                    }
                    if rows.len() == limit {
                        more = true;
                        break 'nodes;
                    }
                    rows.push(json!({"source":a.as_str(),"target":b.as_str(),"kind":kind}));
                }
            }
            hierarchy[side] = json!({"edges":rows,"truncated":more});
        }
        hierarchy["complete"] = json!(
            before.complete()
                && after.complete()
                && before.classification.consistent
                && after.classification.consistent
        );
        body["hierarchy"] = hierarchy;
        Ok(())
    }
}

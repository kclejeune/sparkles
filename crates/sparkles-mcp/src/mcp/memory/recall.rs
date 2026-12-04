//! `recall` (C17 §5.5): the facts around a question or a set of entities, as compact
//! text or JSON, with a citation for each fact.
//!
//! The text format follows C11 §4.10: every term is one escaped line, and structural
//! lines begin with `#`, which no rendered term can, so a value in the data can neither
//! start a line of its own nor forge an entity header, a citation or a status line.

use super::link::{default_labels, literals_of, unavailable};
use super::text::plain_query;
use super::{
    DEFAULT_GRAPH, PROV, RDF_REIFIES, RDF_TYPE, RRF_K, Reader, SPK, graphs_arg, iri, iri_arg,
    is_vector, values_term,
};
use crate::mcp::Outcome;
use crate::mcp::errors::{ErrorContext, ToolError};
use crate::mcp::render::{self, Prefixes, Terms, escape_into};
use crate::mcp::tools::{Tools, bounded, dataset_prefixes, parse};
use oxrdf::{Literal, NamedNode, Term};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sparkles::error::Error;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};

/// Outgoing facts kept per entity.
const OUT_PER_ENTITY: usize = 20;
/// Incoming facts kept per entity.
const IN_PER_ENTITY: usize = 10;
/// An entity with more incoming triples than this is not expanded.
const HUB: usize = 1000;
/// Outgoing rows read per entity to sample from.
const OUT_ROWS: usize = 2000;
/// Literals are cut to this many characters.
const LITERAL_CHARS: usize = 300;
/// Quotes in citations are cut to this many characters.
const QUOTE_CHARS: usize = 300;
/// Literals longer than this are cited by their graph alone (their reifiers are not
/// looked up).
const CITED_LITERAL_BYTES: usize = 4096;
/// Provenance rows sampled per fact, including the writer's 20 derivation reifiers,
/// a passage, its document source and an explicit source.
const PROVENANCE_ROWS_PER_FACT: usize = 32;
/// Metadata rows retained per rendition. No passage text or chunks are read.
const CITATION_RENDITION_ROWS: usize = 20;
/// Terms in a citation metadata lookup's VALUES clause.
const CITATION_METADATA_TERMS: usize = 200;
/// Superseded reifiers read at most.
const SUPERSEDED_ROWS: usize = 10_000;

/// The review status of a fact (C18 §8.8).
#[derive(Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    /// asserted in a graph that `agentGraphs` does not match
    Reviewed,
    /// asserted only in graphs that `agentGraphs` matches
    Unreviewed,
    /// asserted only on the review branch the call reads, not on `main`
    Proposed,
}

impl Status {
    fn as_str(self) -> &'static str {
        match self {
            Status::Reviewed => "reviewed",
            Status::Unreviewed => "unreviewed",
            Status::Proposed => "proposed",
        }
    }
}

/// The factor of seeds whose facts are all unreviewed.
const UNREVIEWED_WEIGHT: f64 = 0.7;
/// Triples whose other graphs one status query looks up.
const STATUS_TRIPLES: usize = 500;

#[derive(Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Format {
    Text,
    Json,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct RecallArgs {
    dataset: Option<String>,
    query: Option<String>,
    seeds: Option<Vec<String>>,
    types: Option<Vec<String>>,
    graphs: Option<Vec<String>>,
    hops: Option<u64>,
    seed_limit: Option<u64>,
    max_triples: Option<u64>,
    max_bytes: Option<u64>,
    include_superseded: Option<bool>,
    format: Option<Format>,
    reasoning: Option<bool>,
    at_commit: Option<u64>,
    at: Option<Value>,
    timeout_seconds: Option<f64>,
    statuses: Option<Vec<Status>>,
    unreviewed_weight: Option<f64>,
    /// a half-life such as `90d`: found seeds rank by the age of their newest fact and
    /// the number of graphs that assert their facts (C18 §8.4)
    recency: Option<String>,
    /// add the report of each seed's community (C22 §2.5)
    #[serde(default)]
    communities: bool,
    /// the level of those communities, 0 being the coarsest (default: the finest)
    community_level: Option<u64>,
    /// cite claim occurrences with their state under this review policy (C25)
    review_policy: Option<String>,
    /// resolve entities through this matching policy's map (C25)
    matching_policy: Option<String>,
    /// the claim occurrences listed at most, with `reviewPolicy`
    max_claims: Option<u64>,
}

/// The community reports a recall adds after its facts (C22 §2.5).
#[derive(Default)]
struct Communities {
    /// the level asked for, or `None` for each seed's finest community
    level: Option<u32>,
    /// each report with the seed numbers its community holds
    reports: Vec<(crate::graphrag::read::ReportRef, Vec<usize>)>,
    /// why no report is shown, when none can be
    unavailable: Option<&'static str>,
}

/// Only the metadata needed to distinguish documents, passages and derivation
/// reifiers in the caller's actual snapshot. Counts are bounded independently of
/// source text, which this reader never loads.
#[derive(Default)]
struct CitationSourceMetadata {
    reifiers: HashSet<NamedNode>,
    renditions: HashMap<NamedNode, Vec<CitationRenditionRow>>,
}

struct CitationRenditionRow {
    length: usize,
    source: Option<(NamedNode, NamedNode)>,
}

impl CitationSourceMetadata {
    fn read(
        r: &Reader,
        candidates: &HashMap<String, (NamedNode, Vec<Term>)>,
    ) -> Result<Self, Error> {
        let nodes: BTreeSet<NamedNode> = candidates
            .values()
            .flat_map(|(_, values)| values)
            .filter_map(|term| match term {
                Term::NamedNode(node) => Some(node.clone()),
                _ => None,
            })
            .collect();
        let mut out = Self::default();
        let nodes: Vec<_> = nodes.into_iter().collect();
        for chunk in nodes.chunks(CITATION_METADATA_TERMS) {
            let values = chunk
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(" ");
            let q = format!(
                "SELECT DISTINCT ?candidate WHERE {{ VALUES ?candidate {{ {values} }} {} }} LIMIT {}",
                r.quads(&format!("?candidate <{RDF_REIFIES}> ?triple"), &[]),
                chunk.len(),
            );
            for row in r.rows(&q, Vec::new())? {
                if let [Some(Term::NamedNode(node))] = row.as_slice() {
                    out.reifiers.insert(node.clone());
                }
            }
        }
        // Parsing an IRI only supplies a lookup key. A passage is recognized below
        // only after visible type and length metadata confirms its bounds.
        let renditions: BTreeSet<_> = nodes
            .iter()
            .filter_map(|node| super::ingest::parse_span(node.as_str()))
            .filter_map(|(rendition, start, end)| {
                (start < end)
                    .then(|| NamedNode::new(rendition).ok())
                    .flatten()
            })
            .collect();
        let renditions: Vec<_> = renditions.into_iter().collect();
        for chunk in renditions.chunks(CITATION_METADATA_TERMS) {
            let values = chunk
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(" ");
            let q = format!(
                "SELECT DISTINCT ?rendition ?length ?sourceGraph ?source WHERE {{ \
                 VALUES ?rendition {{ {values} }} {} OPTIONAL {{ {} }} }} \
                 ORDER BY ?rendition ?sourceGraph ?source ?length LIMIT {}",
                r.quads(
                    &format!("?rendition <{RDF_TYPE}> <{SPK}TextRendition> ; <{SPK}length> ?length"),
                    &[],
                ),
                r.quads_in(
                    &format!("{{ ?source <{SPK}rendition> ?rendition }} UNION {{ ?rendition <{PROV}wasDerivedFrom> ?source }}"),
                    &[],
                    "sourceGraph",
                ),
                chunk.len() * CITATION_RENDITION_ROWS,
            );
            for row in r.rows(&q, Vec::new())? {
                let [
                    Some(Term::NamedNode(rendition)),
                    Some(Term::Literal(length)),
                    graph,
                    source,
                ] = row.as_slice()
                else {
                    continue;
                };
                let Ok(length) = length.value().parse::<usize>() else {
                    continue;
                };
                let rows = out.renditions.entry(rendition.clone()).or_default();
                if rows.len() < CITATION_RENDITION_ROWS {
                    rows.push(CitationRenditionRow {
                        length,
                        source: match (graph, source) {
                            (Some(Term::NamedNode(graph)), Some(Term::NamedNode(source))) => {
                                Some((graph.clone(), source.clone()))
                            }
                            _ => None,
                        },
                    });
                }
            }
        }
        Ok(out)
    }

    /// A stable representative, not an enumeration or a truth/evidence ranking.
    /// Prefer a recognized passage's document in the fact graph, then elsewhere in
    /// the view, then opaque legacy sources. Ties use lexical IRI/term ordering.
    fn source(&self, graph: &NamedNode, candidates: &[Term]) -> Option<Term> {
        let mut document: Option<(u8, &NamedNode)> = None;
        let mut legacy: Option<(String, &Term)> = None;
        for candidate in candidates {
            if let Term::NamedNode(node) = candidate {
                let mut passage = false;
                if let Some((rendition, start, end)) = super::ingest::parse_span(node.as_str())
                    && start < end
                    && let Some(rows) = self.renditions.get(&NamedNode::new_unchecked(rendition))
                {
                    for row in rows.iter().filter(|row| end <= row.length) {
                        passage = true;
                        if let Some((source_graph, source)) = &row.source {
                            let rank = u8::from(source_graph != graph);
                            if document.is_none_or(|(old_rank, old)| {
                                (rank, source.as_str()) < (old_rank, old.as_str())
                            }) {
                                document = Some((rank, source));
                            }
                        }
                    }
                }
                if passage || self.reifiers.contains(node) {
                    continue;
                }
            }
            let lexical = candidate.to_string();
            if legacy.as_ref().is_none_or(|(old, _)| lexical < *old) {
                legacy = Some((lexical, candidate));
            }
        }
        document
            .map(|(_, source)| Term::NamedNode(source.clone()))
            .or_else(|| legacy.map(|(_, source)| source.clone()))
    }
}

/// One quad of the view.
#[derive(Clone)]
struct Fact {
    s: Term,
    p: NamedNode,
    o: Term,
    g: NamedNode,
}

impl Fact {
    fn key(&self) -> String {
        format!("{} {} {} {}", self.s, self.p, self.o, self.g)
    }
}

/// An entity of the result.
struct Entity {
    term: Term,
    seed: Option<usize>,
    hop: usize,
    types: Vec<NamedNode>,
    label: Option<String>,
    /// indexes into the facts, in order
    facts: Vec<usize>,
}

/// The provenance of a fact, from one of its reifiers.
#[derive(Clone, Default, PartialEq, Eq, Hash)]
struct Provenance {
    reifier: Option<Term>,
    source: Option<Term>,
    at: Option<Term>,
    by: Option<Term>,
    confidence: Option<Term>,
    quote: Option<Term>,
}

/// A citation: a graph and the provenance its facts share.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Citation {
    graph: NamedNode,
    /// the indexes of the claim occurrences of the fact's live supports
    claims: Vec<usize>,
    source: Option<Term>,
    at: Option<Term>,
    by: Option<Term>,
    confidence: Option<Term>,
    quote: Option<Term>,
}

/// A superseded or retracted fact.
struct Superseded {
    triple: Term,
    graph: NamedNode,
    reifier: Term,
    at: Option<Term>,
    invalidated: Option<Term>,
    /// the reifiers that name this one with `prov:wasRevisionOf`
    replaced_by: Vec<Term>,
}

struct SeedSearch<'a> {
    q: &'a str,
    types: &'a [NamedNode],
    graphs: &'a [NamedNode],
    limit: usize,
    have_seeds: bool,
    weigh: Option<(&'a crate::assist::MemorySettings, f64)>,
    half_life: Option<f64>,
}

impl Tools<'_> {
    pub fn recall(&self, args: Map<String, Value>) -> Result<Outcome, ToolError> {
        self.recall_with(args, false)
    }

    /// `recall` without seeds or a query, for a caller that names a policy: the
    /// policies and the map are checked at the selected view as `recall` checks them,
    /// and the result holds their metadata with no facts and no claims. Ask uses it
    /// before a question has entities, so no stand-in seed can bring in claims.
    pub fn recall_preflight(&self, args: Map<String, Value>) -> Result<Outcome, ToolError> {
        self.recall_with(args, true)
    }

    fn recall_with(&self, args: Map<String, Value>, preflight: bool) -> Result<Outcome, ToolError> {
        let a: RecallArgs = parse(args)?;
        if preflight
            && (a.query.is_some()
                || a.seeds.as_ref().is_some_and(|s| !s.is_empty())
                || (a.review_policy.is_none() && a.matching_policy.is_none()))
        {
            return Err(ToolError::bad_argument(
                "a preflight names a policy and no query or seeds",
            ));
        }
        let query = a.query.as_deref().map(str::trim).filter(|q| !q.is_empty());
        if a.query.as_ref().is_some_and(|q| q.chars().count() > 2000) {
            return Err(ToolError::bad_argument(
                "query must be at most 2000 characters",
            ));
        }
        let seed_args = a.seeds.clone().unwrap_or_default();
        if seed_args.len() > 20 {
            return Err(ToolError::bad_argument("at most 20 seeds"));
        }
        if query.is_none() && seed_args.is_empty() && !preflight {
            return Err(ToolError::bad_argument("give query, seeds or both"));
        }
        let type_args = a.types.clone().unwrap_or_default();
        if type_args.len() > 5 {
            return Err(ToolError::bad_argument("at most 5 types"));
        }
        let hops = bounded("hops", a.hops, 1, 0, 2)? as usize;
        let seed_limit = bounded("seedLimit", a.seed_limit, 10, 1, 50)? as usize;
        let max_triples = bounded("maxTriples", a.max_triples, 150, 1, 1000)? as usize;
        let max_bytes = bounded(
            "maxBytes",
            a.max_bytes,
            32768.min(self.cfg().max_bytes as u64),
            1024,
            self.cfg().max_bytes as u64,
        )? as usize;
        let format = a.format.unwrap_or(Format::Text);
        let statuses = a
            .statuses
            .clone()
            .unwrap_or_else(|| vec![Status::Reviewed, Status::Unreviewed, Status::Proposed]);
        if statuses.is_empty() {
            return Err(ToolError::bad_argument(
                "statuses must name reviewed, unreviewed or proposed",
            ));
        }
        let weight = a.unreviewed_weight.unwrap_or(UNREVIEWED_WEIGHT);
        if !(0.0..=1.0).contains(&weight) {
            return Err(ToolError::bad_argument(
                "unreviewedWeight must be between 0 and 1",
            ));
        }
        let half_life = match a.recency.as_deref() {
            None => None,
            Some(h) => Some(super::duration_days(h).ok_or_else(|| {
                ToolError::bad_argument("recency is a half-life such as 90d, 12h, 2w or 1y")
            })?),
        };
        let timeout = self.timeout(a.timeout_seconds)?;
        let ds = self.dataset(a.dataset.as_deref())?;
        let memory = crate::assist::memory_settings(&self.server.state, &ds);
        let agent = |g: &NamedNode| memory.is_agent_graph(g.as_str());
        let prefix_map = dataset_prefixes(&ds);
        let seeds_given: Vec<NamedNode> = seed_args
            .iter()
            .map(|s| iri_arg(s, &prefix_map, "seeds"))
            .collect::<Result<_, _>>()?;
        let types: Vec<NamedNode> = type_args
            .iter()
            .map(|t| iri_arg(t, &prefix_map, "types"))
            .collect::<Result<_, _>>()?;
        let graphs = graphs_arg(a.graphs.as_deref(), &prefix_map)?;
        let prefixes = Prefixes::new(&prefix_map);
        let names = prefixes.names();
        let ctx = self.ctx(&names, timeout.as_secs_f64());
        let deadline = self.deadline(timeout);
        let max_claims = match (&a.review_policy, a.max_claims) {
            (None, Some(_)) => {
                return Err(ToolError::bad_argument("maxClaims needs reviewPolicy"));
            }
            (None, None) => 0,
            (Some(_), m) => bounded("maxClaims", m, 50, 1, 200)? as usize,
        };
        let policies = a.review_policy.is_some() || a.matching_policy.is_some();
        // A call that names a policy reads one evidence view, selected from its own
        // selector, and its facts, claims and map all come from that view (C25).
        let view = if policies {
            Some(self.evidence_view(&ds, a.at_commit, a.at.as_ref(), deadline, &ctx)?)
        } else {
            None
        };
        let r = match &view {
            Some(v) => self.reader_on_evidence(&ds, v.clone(), a.reasoning, deadline, &ctx)?,
            None => self.reader(&ds, a.at_commit, a.at.as_ref(), a.reasoning, deadline, &ctx)?,
        };
        let eng = |e| ctx.engine(e);
        let control = sparkles::task::Control {
            deadline: Some(deadline),
            ..sparkles::task::Control::with_cancel(self.call.cancel.clone())
        };
        let matching = match (&view, &a.matching_policy) {
            (Some(v), Some(name)) => Some((
                name.as_str(),
                sparkles::evidence::check_matching_policy(v, name, r.opts.graphs.as_ref())
                    .map_err(|e| policy_error("matchingPolicy", e, &ctx))?,
            )),
            _ => None,
        };

        // the seeds: the given ones first, then the search's best subjects
        let mut seeds: Vec<(Term, Option<Fact>)> = seeds_given
            .iter()
            .map(|s| (Term::NamedNode(s.clone()), None))
            .collect();
        if let Some(q) = query {
            let weigh =
                (!memory.agent_graphs.is_empty() && weight < 1.0).then_some((&memory, weight));
            for found in self.search_seeds(
                &ds,
                &r,
                SeedSearch {
                    q,
                    types: &types,
                    graphs: &graphs,
                    limit: seed_limit,
                    have_seeds: !seeds_given.is_empty(),
                    weigh,
                    half_life,
                },
                &ctx,
            )? {
                if !seeds.iter().any(|(t, _)| *t == found.0) {
                    seeds.push(found);
                }
            }
        }

        // a matching policy's cluster members join their seed at its rank
        let mut ranks: Vec<usize> = (0..seeds.len()).collect();
        let mut resolution: Option<ResolutionDoc> = None;
        if let (Some(v), Some((name, version))) = (&view, &matching) {
            let named: Vec<NamedNode> = seeds
                .iter()
                .filter_map(|(t, _)| match t {
                    Term::NamedNode(n) => Some(n.clone()),
                    _ => None,
                })
                .collect();
            let mut doc = ResolutionDoc::new(name, *version);
            doc.read(v, &named, &r, &control)
                .map_err(|e| policy_error("matchingPolicy", e, &ctx))?;
            let mut joined: Vec<(Term, Option<Fact>)> = Vec::new();
            let mut joined_ranks: Vec<usize> = Vec::new();
            let mut present: HashSet<String> = seeds.iter().map(|(t, _)| t.to_string()).collect();
            for (rank, (seed, fact)) in seeds.iter().enumerate() {
                joined.push((seed.clone(), fact.clone()));
                joined_ranks.push(rank);
                if let Term::NamedNode(n) = seed
                    && let Some(e) = doc.entities.get(n.as_str())
                {
                    for m in e.members.iter() {
                        if present.insert(Term::NamedNode(m.clone()).to_string()) {
                            joined.push((Term::NamedNode(m.clone()), None));
                            joined_ranks.push(rank);
                        }
                    }
                }
            }
            seeds = joined;
            ranks = joined_ranks;
            resolution = Some(doc);
        }

        // the facts around each seed, breadth first, seed by seed
        let mut facts: Vec<Fact> = Vec::new();
        let mut keys: HashSet<String> = HashSet::new();
        let mut entities: Vec<Entity> = Vec::new();
        let mut visited: HashMap<String, usize> = HashMap::new();
        let mut complete = true;
        let status_kept: Option<Vec<Status>>;
        let budget = max_triples + 1;
        'seeds: for (i, (seed, fact)) in seeds.iter().enumerate() {
            let rank = ranks[i];
            let mut queue: VecDeque<(Term, usize)> = VecDeque::from([(seed.clone(), 0)]);
            let mut first = fact.clone();
            while let Some((e, hop)) = queue.pop_front() {
                if facts.len() >= budget {
                    complete = false;
                    break 'seeds;
                }
                let key = e.to_string();
                if let Some(&i) = visited.get(&key) {
                    if hop == 0 && entities[i].seed.is_none() {
                        entities[i].seed = Some(rank + 1);
                    }
                    continue;
                }
                let (types_of, out, inc, hub) = self.around(&r, &e, &graphs).map_err(eng)?;
                let mut entity = Entity {
                    term: e.clone(),
                    seed: (hop == 0).then_some(rank + 1),
                    hop,
                    types: types_of,
                    label: None,
                    facts: Vec::new(),
                };
                let mut add = |f: Fact, entity: &mut Entity, facts: &mut Vec<Fact>| {
                    if keys.insert(f.key()) {
                        entity.facts.push(facts.len());
                        facts.push(f);
                    }
                };
                if let Some(f) = first.take() {
                    add(f, &mut entity, &mut facts);
                }
                let mut next: Vec<Term> = Vec::new();
                for f in out {
                    if matches!(f.o, Term::NamedNode(_) | Term::BlankNode(_)) {
                        next.push(f.o.clone());
                    }
                    add(f, &mut entity, &mut facts);
                }
                for f in inc {
                    next.push(f.s.clone());
                    add(f, &mut entity, &mut facts);
                }
                visited.insert(key, entities.len());
                entities.push(entity);
                if !hub && hop < hops {
                    for n in next {
                        if !visited.contains_key(&n.to_string()) {
                            queue.push_back((n, hop + 1));
                        }
                    }
                }
            }
        }
        if facts.len() > max_triples {
            complete = false;
        }
        // the review status of each fact, and the statuses asked for
        let status: Option<Vec<Status>> = if memory.agent_graphs.is_empty() {
            None
        } else {
            let mut st = fact_statuses(&r, &facts, &agent).map_err(eng)?;
            self.mark_proposed(&ds, &facts, &mut st, deadline, &ctx)?;
            Some(st)
        };
        if let Some(st) = &status
            && ![Status::Reviewed, Status::Unreviewed, Status::Proposed]
                .iter()
                .all(|s| statuses.contains(s))
        {
            let mut remap: Vec<Option<usize>> = Vec::with_capacity(facts.len());
            let mut kept: Vec<Fact> = Vec::new();
            let mut kept_status: Vec<Status> = Vec::new();
            for (f, s) in facts.into_iter().zip(st) {
                if statuses.contains(s) {
                    remap.push(Some(kept.len()));
                    kept.push(f);
                    kept_status.push(*s);
                } else {
                    remap.push(None);
                }
            }
            facts = kept;
            for e in &mut entities {
                e.facts = e.facts.iter().filter_map(|&i| remap[i]).collect();
            }
            // entities reached only through facts left out are dropped, seeds stay
            entities.retain(|e| e.seed.is_some() || !e.facts.is_empty());
            status_kept = Some(kept_status);
        } else {
            status_kept = status;
        }

        // labels of the entities
        let iris: Vec<NamedNode> = entities
            .iter()
            .filter_map(|e| match &e.term {
                Term::NamedNode(n) => Some(n.clone()),
                _ => None,
            })
            .collect();
        let labels = literals_of(&r, &iris, &default_labels(), &graphs).map_err(eng)?;
        for e in &mut entities {
            if let Term::NamedNode(n) = &e.term
                && let Some(v) = labels.get(n.as_str())
            {
                let refs: Vec<(usize, &Literal)> = v.iter().map(|(r, l)| (*r, l)).collect();
                e.label = render::choose_ranked(&refs, "en");
            }
        }
        // the provenance of each fact
        let provenance = self.provenance(&r, &facts).map_err(eng)?;
        // the entities of the result, resolved through the matching policy's map
        if let (Some(v), Some(doc)) = (&view, resolution.as_mut()) {
            let named: Vec<NamedNode> = entities
                .iter()
                .filter_map(|e| match &e.term {
                    Term::NamedNode(n) => Some(n.clone()),
                    _ => None,
                })
                .collect();
            doc.read(v, &named, &r, &control)
                .map_err(|e| policy_error("matchingPolicy", e, &ctx))?;
        }
        // the claim occurrences of the review policy
        let claims = match (&view, &a.review_policy) {
            (Some(v), Some(name)) => Some(
                ClaimsDoc::read(v, name, &r, &facts, &entities, max_claims, &control)
                    .map_err(|e| policy_error("reviewPolicy", e, &ctx))?,
            ),
            _ => None,
        };
        let superseded = if a.include_superseded.unwrap_or(false) {
            let subjects: HashSet<String> = entities.iter().map(|e| e.term.to_string()).collect();
            self.superseded(&r, &subjects, &graphs, max_triples)
                .map_err(eng)?
        } else {
            Vec::new()
        };
        let conflicts = self.conflicts(&ds, &r, &entities, &facts, &ctx)?;
        let communities = if a.communities {
            let level = match a.community_level {
                None => None,
                Some(l) if l <= 64 => Some(l as u32),
                Some(_) => {
                    return Err(ToolError::bad_argument(
                        "communityLevel must be between 0 and 64",
                    ));
                }
            };
            let community_filter = crate::graphrag::read::Filter {
                reviewed_only: false,
                review_policy_iri: claims.as_ref().map(|c| c.policy.iri.as_str()),
            };
            self.seed_communities(&ds, &r, &entities, level, community_filter)
                .map_err(eng)?
        } else {
            Communities::default()
        };
        let doc = Doc {
            dataset: &ds.name,
            commit: r.commit(),
            seeds: seeds.len(),
            entities: &entities,
            facts: &facts,
            provenance: &provenance,
            superseded: &superseded,
            conflicts: &conflicts,
            prefixes: &prefixes,
            status: status_kept.as_deref(),
            agent: &agent,
            communities: a.communities.then_some(&communities),
            claims: claims.as_ref(),
            resolution: resolution.as_ref(),
        };
        // the most facts that fit in maxTriples and maxBytes
        let total = facts.len().min(max_triples);
        let render = |n: usize, k: usize| {
            let truncated = n < facts.len() || !complete;
            let s = match format {
                Format::Text => doc.text(n, k, truncated),
                Format::Json => doc.json(n, k, truncated),
            };
            (s.len() <= max_bytes).then_some(s)
        };
        // the facts first: a fact whose cited claims do not all fit is left out, then
        // the claims about the result that no kept fact cites fill the remaining room
        let fits = |n: usize| -> Option<String> {
            let Some(c) = &claims else {
                return render(n, 0);
            };
            let (cited, extra) = c.section_parts(&doc, n);
            if cited.len() > c.max {
                return None;
            }
            let room = extra.len().min(c.max - cited.len());
            if let Some(s) = render(n, room) {
                return Some(s);
            }
            let mut best = render(n, 0)?;
            let (mut lo, mut hi) = (0usize, room);
            while lo + 1 < hi {
                let mid = (lo + hi) / 2;
                match render(n, mid) {
                    Some(s) => {
                        best = s;
                        lo = mid;
                    }
                    None => hi = mid,
                }
            }
            Some(best)
        };
        let best = match fits(total) {
            Some(s) => Some(s),
            None => {
                let (mut lo, mut hi) = (0usize, total);
                let mut best = fits(0);
                while lo + 1 < hi {
                    let mid = (lo + hi) / 2;
                    match fits(mid) {
                        Some(s) => {
                            best = Some(s);
                            lo = mid;
                        }
                        None => hi = mid,
                    }
                }
                best
            }
        };
        let text = best.ok_or_else(|| {
            ToolError::bad_argument(format!(
                "even without facts the result is larger than maxBytes ({max_bytes}); raise maxBytes or narrow the call"
            ))
        })?;
        Ok(Outcome::Text(text))
    }

    /// The seeds a search finds for `q`: the best rows of the full-text index and of
    /// the embedding index, fused by reciprocal rank as `spk:hybridSearch` fuses them,
    /// one per subject. A hit on a reifier counts as a hit on its triple's subject, and
    /// brings that fact along.
    fn search_seeds(
        &self,
        ds: &crate::state::Dataset,
        r: &Reader,
        search: SeedSearch<'_>,
        ctx: &ErrorContext,
    ) -> Result<Vec<(Term, Option<Fact>)>, ToolError> {
        let SeedSearch {
            q,
            types,
            graphs,
            limit,
            have_seeds,
            weigh,
            half_life,
        } = search;
        let eng = |e| ctx.engine(e);
        let text = if ds.dataset.indexes().text().enabled() {
            Some(
                match ds
                    .dataset
                    .indexes()
                    .text()
                    .status()
                    .map(|s| s.config.predicates)
                {
                    Some(sparkles::text::PredicateSet::Only(p)) => {
                        p.iter().map(|p| iri(p)).collect()
                    }
                    _ => Vec::new(),
                },
            )
        } else {
            None
        };
        let vector = self.first_embedding(ds);
        if text.is_none() && vector.is_none() {
            if have_seeds {
                return Ok(Vec::new());
            }
            return Err(ToolError::new(
                "no-search-index",
                400,
                format!(
                    "dataset {} has no full-text index and no embedding index, so recall cannot find entities for a query",
                    ds.name
                ),
            )
            .hint("pass seeds (entity IRIs, for example from link_entities), or ask an administrator to enable full-text search"));
        }
        let mut lists: Vec<HashMap<String, usize>> = Vec::new();
        let mut failure: Option<Error> = None;
        if let (Some(preds), Some(plain)) = (&text, plain_query(q)) {
            match self.text_hits(r, preds, &plain, graphs) {
                Ok(hits) => lists.push(rank_terms(hits.into_iter().map(|(s, sc, _)| (s, sc)))),
                Err(e) if unavailable(&e) => failure = Some(e),
                Err(e) => return Err(eng(e)),
            }
        }
        if let Some(pred) = &vector {
            match self.vector_hits(r, pred, q, graphs) {
                Ok(hits) => lists.push(rank_terms(hits.into_iter())),
                Err(e) if unavailable(&e) => {
                    failure.get_or_insert(e);
                }
                Err(e) => return Err(eng(e)),
            }
        }
        if lists.is_empty()
            && let Some(e) = failure
            && !have_seeds
        {
            return Err(eng(e));
        }
        let mut hits: Vec<(String, f64)> = sparkles::rank::fuse_rrf(
            lists
                .iter()
                .map(|l| (1.0, l.iter().map(|(s, rank)| (s.clone(), *rank)))),
            RRF_K,
        );
        // seeds whose facts are all unreviewed count for less (C18 §8.8)
        if let Some((memory, w)) = weigh
            && !hits.is_empty()
        {
            hits.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            hits.truncate((4 * limit).max(20));
            let subjects: Vec<NamedNode> = hits.iter().map(|(s, _)| iri(s)).collect();
            let q = format!(
                "SELECT DISTINCT ?s ?g WHERE {{ {} {} }} LIMIT {}",
                super::values_iris("s", &subjects),
                r.quads("?s ?p ?o", graphs),
                subjects.len() * 20
            );
            let mut reviewed: HashSet<String> = HashSet::new();
            let mut seen: HashSet<String> = HashSet::new();
            for row in r.rows(&q, Vec::new()).map_err(eng)? {
                if let [Some(Term::NamedNode(s)), Some(Term::NamedNode(g))] = row.as_slice() {
                    seen.insert(s.as_str().to_string());
                    if !memory.is_agent_graph(g.as_str()) {
                        reviewed.insert(s.as_str().to_string());
                    }
                }
            }
            for (s, score) in &mut hits {
                if seen.contains(s.as_str()) && !reviewed.contains(s.as_str()) {
                    *score *= w;
                }
            }
        }
        // C18 §8.4: recent facts and facts that several graphs assert rank first
        if let Some(h) = half_life
            && !hits.is_empty()
        {
            hits.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            hits.truncate((4 * limit).max(20));
            let subjects: Vec<NamedNode> = hits.iter().map(|(s, _)| iri(s)).collect();
            let factors = recency_factors(r, &subjects, graphs, h).map_err(eng)?;
            for (s, score) in &mut hits {
                if let Some(f) = factors.get(s.as_str()) {
                    *score *= f;
                }
            }
        }
        hits.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        // reifiers stand for their triple's subject
        let hit_iris: Vec<NamedNode> = hits.iter().map(|(s, _)| iri(s)).collect();
        let reified = reified_by(r, &hit_iris, graphs).map_err(eng)?;
        let mut out: Vec<(Term, Option<Fact>)> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for (s, _) in &hits {
            let (subject, fact) = match reified.get(s) {
                Some(f) => (f.s.clone(), Some(f.clone())),
                None => (Term::NamedNode(iri(s)), None),
            };
            if seen.insert(subject.to_string()) {
                out.push((subject, fact));
            }
        }
        // the types the seeds must have
        if !types.is_empty() {
            let allowed: BTreeSet<String> = {
                let mut a: BTreeSet<String> =
                    types.iter().map(|t| t.as_str().to_string()).collect();
                let q = format!(
                    "SELECT DISTINCT ?sub WHERE {{ {} {} }} LIMIT 10000",
                    super::values_iris("c", types),
                    r.quads(&format!("?sub <{}>+ ?c", super::RDFS_SUBCLASS), &[])
                );
                for row in r.rows(&q, Vec::new()).map_err(eng)? {
                    if let Some(Some(Term::NamedNode(s))) = row.first() {
                        a.insert(s.as_str().to_string());
                    }
                }
                a
            };
            let named: Vec<NamedNode> = out
                .iter()
                .filter_map(|(t, _)| match t {
                    Term::NamedNode(n) => Some(n.clone()),
                    _ => None,
                })
                .collect();
            let have = super::link::types_of(r, &named, graphs).map_err(eng)?;
            out.retain(|(t, _)| match t {
                Term::NamedNode(n) => have
                    .get(n.as_str())
                    .is_some_and(|ts| ts.iter().any(|t| allowed.contains(t.as_str()))),
                _ => false,
            });
        }
        out.truncate(limit);
        Ok(out)
    }

    /// The report of each seed's community at `level`, or of its finest community, read
    /// through the caller's view, which the disclosure guard restricts.
    fn seed_communities(
        &self,
        ds: &crate::state::Dataset,
        r: &Reader,
        entities: &[Entity],
        level: Option<u32>,
        filter: crate::graphrag::read::Filter<'_>,
    ) -> Result<Communities, Error> {
        use crate::graphrag::read;
        let settings: crate::graphrag::settings::GraphragSettings =
            crate::settings::effective(&self.server.state, ds, &crate::settings::GRAPHRAG);
        if !settings.enabled {
            return Ok(Communities {
                unavailable: Some("off"),
                ..Default::default()
            });
        }
        let graph = settings.reports_graph;
        let opts = r.timed()?;
        if !r.readable_graph(&opts, &graph)? {
            return Ok(Communities {
                unavailable: Some("access"),
                ..Default::default()
            });
        }
        let mut seeds: Vec<(usize, String)> = entities
            .iter()
            .filter_map(|e| match (&e.term, e.seed) {
                (Term::NamedNode(n), Some(s)) => Some((s, n.as_str().to_string())),
                _ => None,
            })
            .collect();
        seeds.sort();
        let members: Vec<String> = seeds.iter().map(|(_, s)| s.clone()).collect();
        let found = r.reports_of_members(&opts, &graph, &members, level, filter)?;
        let mut reports: Vec<(read::ReportRef, Vec<usize>)> = Vec::new();
        for (m, rep) in found {
            let n = seeds.iter().find(|(_, s)| *s == m).map_or(0, |(n, _)| *n);
            match reports.iter_mut().find(|(r, _)| r.iri == rep.iri) {
                Some((_, l)) => l.push(n),
                None => reports.push((rep, vec![n])),
            }
        }
        Ok(Communities {
            level,
            reports,
            unavailable: None,
        })
    }

    /// The predicate of the first vector index, by name, whose provider embeds query
    /// text.
    pub(super) fn first_embedding(&self, ds: &crate::state::Dataset) -> Option<NamedNode> {
        let mut list = ds.dataset.indexes().vector().list();
        list.sort_by(|a, b| a.name.cmp(&b.name));
        list.into_iter()
            .find(|s| s.embedding.as_ref().is_some_and(|e| e.config.query_text))
            .map(|s| iri(&s.predicate))
    }

    /// An entity's types, its sampled outgoing and incoming facts, and whether it is a
    /// hub (more than [`HUB`] incoming triples).
    #[allow(clippy::type_complexity)]
    fn around(
        &self,
        r: &Reader,
        e: &Term,
        graphs: &[NamedNode],
    ) -> Result<(Vec<NamedNode>, Vec<Fact>, Vec<Fact>, bool), Error> {
        let bind = vec![("r".to_string(), e.clone())];
        let rows = r.rows(
            &format!(
                "SELECT ?p ?o ?g WHERE {{ {} }} LIMIT {OUT_ROWS}",
                r.quads("?r ?p ?o", graphs)
            ),
            bind.clone(),
        )?;
        let mut types: Vec<NamedNode> = Vec::new();
        let mut out: Vec<Fact> = Vec::new();
        for row in rows {
            let [Some(Term::NamedNode(p)), Some(o), Some(Term::NamedNode(g))] = row.as_slice()
            else {
                continue;
            };
            if p.as_str() == RDF_TYPE {
                if let Term::NamedNode(t) = o
                    && !types.contains(t)
                    && types.len() < 3
                {
                    types.push(t.clone());
                }
                continue;
            }
            if is_vector(o) || p.as_str() == RDF_REIFIES {
                continue;
            }
            out.push(Fact {
                s: e.clone(),
                p: p.clone(),
                o: o.clone(),
                g: g.clone(),
            });
        }
        let rows = r.rows(
            &format!(
                "SELECT ?s ?p ?g WHERE {{ {} }} LIMIT {}",
                r.quads("?s ?p ?r", graphs),
                HUB + 1
            ),
            bind,
        )?;
        let hub = rows.len() > HUB;
        let mut inc: Vec<Fact> = Vec::new();
        for row in rows {
            let [Some(s), Some(Term::NamedNode(p)), Some(Term::NamedNode(g))] = row.as_slice()
            else {
                continue;
            };
            if p.as_str() == RDF_TYPE || matches!(s, Term::Literal(_)) {
                continue;
            }
            inc.push(Fact {
                s: s.clone(),
                p: p.clone(),
                o: e.clone(),
                g: g.clone(),
            });
        }
        Ok((
            types,
            round_robin(out, OUT_PER_ENTITY),
            round_robin(inc, IN_PER_ENTITY),
            hub,
        ))
    }

    /// The provenance of the facts from the reifiers that reify each in its own graph
    /// and have not been invalidated: one entry per fact key, from its first reifier.
    fn provenance(&self, r: &Reader, facts: &[Fact]) -> Result<HashMap<String, Provenance>, Error> {
        let mut out: HashMap<String, Provenance> = HashMap::new();
        let mut rows: Vec<String> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for f in facts {
            let (Some(s), Some(o)) = (values_term(&f.s), values_term(&f.o)) else {
                continue;
            };
            if o.len() > CITED_LITERAL_BYTES {
                continue;
            }
            let row = format!("({s} {} {o})", f.p);
            if seen.insert(row.clone()) {
                rows.push(row);
            }
        }
        for chunk in rows.chunks(200) {
            let pattern = format!(
                "?r <{RDF_REIFIES}> <<( ?s ?p ?o )>> . \
                 FILTER NOT EXISTS {{ ?r <{PROV}wasInvalidatedBy> ?x }} \
                 OPTIONAL {{ ?r <{PROV}wasDerivedFrom> ?src }} \
                 OPTIONAL {{ ?r <{PROV}generatedAtTime> ?at }} \
                 OPTIONAL {{ ?r <{PROV}wasGeneratedBy> ?act OPTIONAL {{ ?act <{PROV}wasAssociatedWith> ?by }} }} \
                 OPTIONAL {{ ?r <{SPK}confidence> ?conf }} \
                 OPTIONAL {{ ?r <{SPK}quote> ?quote }}"
            );
            let q = format!(
                "SELECT ?s ?p ?o ?g ?r ?src ?at ?by ?conf ?quote WHERE {{ VALUES (?s ?p ?o) {{ {} }} {} }} LIMIT {}",
                chunk.join(" "),
                r.quads(&pattern, &[]),
                chunk.len() * PROVENANCE_ROWS_PER_FACT
            );
            let mut candidates: HashMap<String, (NamedNode, Vec<Term>)> = HashMap::new();
            for row in r.rows(&q, Vec::new())? {
                let [
                    Some(s),
                    Some(Term::NamedNode(p)),
                    Some(o),
                    Some(Term::NamedNode(g)),
                    Some(reifier),
                    src,
                    at,
                    by,
                    conf,
                    quote,
                ] = row.as_slice()
                else {
                    continue;
                };
                let key = Fact {
                    s: s.clone(),
                    p: p.clone(),
                    o: o.clone(),
                    g: g.clone(),
                }
                .key();
                let provenance = out.entry(key.clone()).or_insert_with(|| Provenance {
                    reifier: Some(reifier.clone()),
                    source: None,
                    at: at.clone(),
                    by: by.clone(),
                    confidence: conf.clone(),
                    quote: quote.clone(),
                });
                // Source, passage and derivation reifiers share wasDerivedFrom. Keep
                // candidates only for the reifier whose other fields were selected.
                if provenance.reifier.as_ref() == Some(reifier)
                    && let Some(src) = src
                {
                    let (_, values) = candidates
                        .entry(key)
                        .or_insert_with(|| (g.clone(), Vec::new()));
                    if values.len() < PROVENANCE_ROWS_PER_FACT && !values.contains(src) {
                        values.push(src.clone());
                    }
                }
            }
            let metadata = CitationSourceMetadata::read(r, &candidates)?;
            for (key, (graph, values)) in candidates {
                if let Some(provenance) = out.get_mut(&key) {
                    provenance.source = metadata.source(&graph, &values);
                }
            }
        }
        Ok(out)
    }

    /// The superseded and retracted facts of the given subjects: reifiers in the view
    /// with `prov:wasInvalidatedBy`.
    fn superseded(
        &self,
        r: &Reader,
        subjects: &HashSet<String>,
        graphs: &[NamedNode],
        max: usize,
    ) -> Result<Vec<Superseded>, Error> {
        let q = format!(
            "SELECT ?r ?tt ?g ?at ?inv WHERE {{ {} }} LIMIT {SUPERSEDED_ROWS}",
            r.quads(
                &format!(
                    "?r <{PROV}wasInvalidatedBy> ?x ; <{RDF_REIFIES}> ?tt . \
                     OPTIONAL {{ ?r <{PROV}generatedAtTime> ?at }} \
                     OPTIONAL {{ ?r <{PROV}invalidatedAtTime> ?inv }}"
                ),
                graphs
            )
        );
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for row in r.rows(&q, Vec::new())? {
            let [
                Some(reifier),
                Some(Term::Triple(t)),
                Some(Term::NamedNode(g)),
                at,
                inv,
            ] = row.as_slice()
            else {
                continue;
            };
            if !subjects.contains(&Term::from(t.subject.clone()).to_string()) {
                continue;
            }
            if !seen.insert(format!("{reifier} {g}")) {
                continue;
            }
            out.push(Superseded {
                triple: Term::Triple(t.clone()),
                graph: g.clone(),
                reifier: reifier.clone(),
                at: at.clone(),
                invalidated: inv.clone(),
                replaced_by: Vec::new(),
            });
            if out.len() >= max {
                break;
            }
        }
        // the revisions that replace them, in any graph of the view
        let named: Vec<NamedNode> = out
            .iter()
            .filter_map(|s| match &s.reifier {
                Term::NamedNode(n) => Some(n.clone()),
                _ => None,
            })
            .collect();
        if !named.is_empty() {
            let q = format!(
                "SELECT DISTINCT ?r ?nr WHERE {{ {} {} }} LIMIT {}",
                super::values_iris("r", &named),
                r.quads(&format!("?nr <{PROV}wasRevisionOf> ?r"), &[]),
                named.len() * 4
            );
            for row in r.rows(&q, Vec::new())? {
                if let [Some(old), Some(new)] = row.as_slice() {
                    for s in out.iter_mut().filter(|s| s.reifier == *old) {
                        if !s.replaced_by.contains(new) {
                            s.replaced_by.push(new.clone());
                        }
                    }
                }
            }
        }
        Ok(out)
    }

    /// The facts in conflict: values of a predicate that the constraints layer limits to
    /// one for a class of the entity, coming from several graphs. Each conflict lists
    /// the facts' indexes. Without the `info` endpoint the layer is not read.
    fn conflicts(
        &self,
        ds: &crate::state::Dataset,
        r: &Reader,
        entities: &[Entity],
        facts: &[Fact],
        ctx: &ErrorContext,
    ) -> Result<Vec<Vec<usize>>, ToolError> {
        if self.info_endpoint(&ds.name).is_err() || facts.is_empty() {
            return Ok(Vec::new());
        }
        let view = self
            .call
            .principal
            .view(&ds.name, crate::auth::Endpoint::Info);
        let layer = match r.constraints(ds, view.as_deref()) {
            Ok(Some(l)) => l,
            Ok(None)
            | Err(Error::Unsupported(_))
            | Err(Error::NotFound(_))
            | Err(Error::Invalid(_)) => {
                return Ok(Vec::new());
            }
            Err(e) => return Err(ctx.engine(e)),
        };
        let mut single: HashMap<&str, BTreeSet<&str>> = HashMap::new();
        for src in &layer.sources {
            for c in &src.classes {
                for p in &c.properties {
                    if p.max_count == Some(1) {
                        single
                            .entry(c.class.as_str())
                            .or_default()
                            .insert(p.path.as_str());
                    }
                }
            }
        }
        let mut out = Vec::new();
        for e in entities {
            let preds: BTreeSet<&str> = e
                .types
                .iter()
                .filter_map(|t| single.get(t.as_str()))
                .flatten()
                .copied()
                .collect();
            for p in preds {
                let idx: Vec<usize> = facts
                    .iter()
                    .enumerate()
                    .filter(|(_, f)| f.s == e.term && f.p.as_str() == p)
                    .map(|(i, _)| i)
                    .collect();
                let values: BTreeSet<String> =
                    idx.iter().map(|&i| facts[i].o.to_string()).collect();
                let graphs: BTreeSet<&str> = idx.iter().map(|&i| facts[i].g.as_str()).collect();
                if values.len() > 1 && graphs.len() > 1 {
                    out.push(idx);
                }
            }
        }
        Ok(out)
    }
}

/// One rank per subject term, best score first, ties sharing a rank.
/// The status of each fact: `reviewed` when its triple is asserted in a graph of the
/// view that is not agent memory, else `unreviewed`. A fact in an agent graph has its
/// other graphs looked up, at most [`STATUS_TRIPLES`] triples in one query; a triple
/// with a blank node keeps the status of the graphs it was read from.
fn fact_statuses(
    r: &Reader,
    facts: &[Fact],
    agent: &dyn Fn(&NamedNode) -> bool,
) -> Result<Vec<Status>, Error> {
    let triple = |f: &Fact| format!("{} {} {}", f.s, f.p, f.o);
    let mut reviewed: HashSet<String> = facts.iter().filter(|f| !agent(&f.g)).map(triple).collect();
    let mut rows: Vec<String> = Vec::new();
    let mut asked: HashSet<String> = HashSet::new();
    for f in facts {
        let t = triple(f);
        if reviewed.contains(&t) || rows.len() >= STATUS_TRIPLES || !asked.insert(t) {
            continue;
        }
        if let (Some(s), Some(o)) = (values_term(&f.s), values_term(&f.o)) {
            rows.push(format!("({s} {} {o})", f.p));
        }
    }
    if !rows.is_empty() {
        let q = format!(
            "SELECT DISTINCT ?s ?p ?o ?g WHERE {{ VALUES (?s ?p ?o) {{ {} }} {} }} LIMIT {}",
            rows.join(" "),
            r.quads("?s ?p ?o", &[]),
            rows.len() * 8
        );
        for row in r.rows(&q, Vec::new())? {
            if let [
                Some(s),
                Some(Term::NamedNode(p)),
                Some(o),
                Some(Term::NamedNode(g)),
            ] = row.as_slice()
                && !agent(g)
            {
                reviewed.insert(format!("{s} {p} {o}"));
            }
        }
    }
    Ok(facts
        .iter()
        .map(|f| {
            if reviewed.contains(&triple(f)) {
                Status::Reviewed
            } else {
                Status::Unreviewed
            }
        })
        .collect())
}

impl Tools<'_> {
    /// On a branch other than `main`, the facts whose triple `main` does not assert in
    /// any graph the caller reads there are `proposed` (C18 §8.8).
    fn mark_proposed(
        &self,
        ds: &crate::state::Dataset,
        facts: &[Fact],
        status: &mut [Status],
        deadline: std::time::Instant,
        ctx: &crate::mcp::errors::ErrorContext,
    ) -> Result<(), ToolError> {
        let on_branch = self
            .call
            .principal
            .branch
            .as_deref()
            .is_some_and(|b| b != sparkles::branch::MAIN);
        let Some(main) = ds.main().filter(|_| on_branch) else {
            return Ok(());
        };
        let call = crate::mcp::Call {
            arrived: self.call.arrived,
            cancel: self.call.cancel.clone(),
            request_id: self.call.request_id.clone(),
            principal: self.call.principal.clone().on_branch(None),
            headers: None,
            held: None,
            grant: self.call.grant.clone(),

            preparation: self.call.preparation.clone(),
            stored_writes: self.call.stored_writes,
        };
        let t = Tools {
            server: self.server,
            call: &call,
        };
        let r = t.reader(&main, None, None, Some(false), deadline, ctx)?;
        let triple = |f: &Fact| format!("{} {} {}", f.s, f.p, f.o);
        let mut rows: Vec<String> = Vec::new();
        let mut asked: HashSet<String> = HashSet::new();
        for f in facts {
            if rows.len() < STATUS_TRIPLES
                && asked.insert(triple(f))
                && let (Some(s), Some(o)) = (values_term(&f.s), values_term(&f.o))
            {
                rows.push(format!("({s} {} {o})", f.p));
            }
        }
        if rows.is_empty() {
            return Ok(());
        }
        let q = format!(
            "SELECT DISTINCT ?s ?p ?o WHERE {{ VALUES (?s ?p ?o) {{ {} }} {} }}",
            rows.join(" "),
            r.quads("?s ?p ?o", &[]),
        );
        let mut on_main: HashSet<String> = HashSet::new();
        for row in r.rows(&q, Vec::new()).map_err(|e| ctx.engine(e))? {
            if let [Some(s), Some(p), Some(o)] = row.as_slice() {
                on_main.insert(format!("{s} {p} {o}"));
            }
        }
        for (f, s) in facts.iter().zip(status.iter_mut()) {
            let t = triple(f);
            if asked.contains(&t) && !on_main.contains(&t) {
                *s = Status::Proposed;
            }
        }
        Ok(())
    }
}

pub(super) fn rank_terms(hits: impl Iterator<Item = (NamedNode, f64)>) -> HashMap<String, usize> {
    let mut best: HashMap<String, f64> = HashMap::new();
    for (s, score) in hits {
        let e = best.entry(s.as_str().to_string()).or_insert(score);
        if score > *e {
            *e = score;
        }
    }
    let scores: Vec<f64> = best.values().copied().collect();
    best.iter()
        .map(|(s, &v)| (s.clone(), 1 + scores.iter().filter(|&&o| o > v).count()))
        .collect()
}

/// Rows the recency factor reads per subject at most.
const RECENCY_ROWS: usize = 200;

/// The recency factor of each subject (C18 §8.4): `0.5 ^ (age / halfLife)`, where the
/// age is that of the newest `prov:generatedAtTime` among the live reifiers of the
/// subject's facts, times `1 + log2(sources)`, where `sources` is the largest number of
/// graphs that assert one of its facts. A graph that is `mem:copyOf` another graph
/// asserting the same fact does not count. A hit that is a reifier is weighed by the
/// fact it reifies. Subjects without reified facts keep their age factor of 1.
fn recency_factors(
    r: &Reader,
    subjects: &[NamedNode],
    graphs: &[NamedNode],
    half_life: f64,
) -> Result<HashMap<String, f64>, Error> {
    let mut out: HashMap<String, f64> = HashMap::new();
    if subjects.is_empty() {
        return Ok(out);
    }
    // a reifier hit stands for its triple's subject
    let reified = reified_by(r, subjects, graphs)?;
    let subject_of = |s: &NamedNode| -> Option<Term> {
        match reified.get(s.as_str()) {
            Some(f) => Some(f.s.clone()),
            None => Some(Term::NamedNode(s.clone())),
        }
    };
    let terms: Vec<Term> = {
        let mut seen = HashSet::new();
        subjects
            .iter()
            .filter_map(subject_of)
            .filter(|t| seen.insert(t.to_string()))
            .collect()
    };
    let values: Vec<String> = terms.iter().filter_map(values_term).collect();
    if values.is_empty() {
        return Ok(out);
    }
    let vals = format!("VALUES ?s {{ {} }}", values.join(" "));
    // the graphs of each fact
    let q = format!(
        "SELECT ?s ?p ?o ?g WHERE {{ {vals} {} FILTER(!isTRIPLE(?o)) }} LIMIT {}",
        r.quads("?s ?p ?o", graphs),
        values.len() * RECENCY_ROWS
    );
    let mut fact_graphs: HashMap<String, (String, HashSet<String>)> = HashMap::new();
    let mut all_graphs: HashSet<String> = HashSet::new();
    for row in r.rows(&q, Vec::new())? {
        if let [Some(s), Some(p), Some(o), Some(Term::NamedNode(g))] = row.as_slice() {
            all_graphs.insert(g.as_str().to_string());
            fact_graphs
                .entry(format!("{s} {p} {o}"))
                .or_insert_with(|| (s.to_string(), HashSet::new()))
                .1
                .insert(g.as_str().to_string());
        }
    }
    // a copy and its original count as one source
    let mut copies: HashMap<String, HashSet<String>> = HashMap::new();
    let gs: Vec<NamedNode> = all_graphs.iter().map(|g| iri(g)).collect();
    for chunk in gs.chunks(200) {
        let q = format!(
            "SELECT ?g ?o WHERE {{ {} GRAPH ?g {{ ?g <urn:x-sparkles:mem:copyOf> ?o }} }}",
            super::values_iris("g", chunk)
        );
        for row in r.rows(&q, Vec::new())? {
            if let [Some(Term::NamedNode(g)), Some(Term::NamedNode(o))] = row.as_slice() {
                copies
                    .entry(g.as_str().to_string())
                    .or_default()
                    .insert(o.as_str().to_string());
            }
        }
    }
    let mut sources: HashMap<String, usize> = HashMap::new();
    for (s, gs) in fact_graphs.values() {
        let n = gs
            .iter()
            .filter(|g| {
                !copies
                    .get(*g)
                    .is_some_and(|o| gs.iter().any(|h| h != *g && o.contains(h)))
            })
            .count()
            .max(1);
        let e = sources.entry(s.clone()).or_insert(1);
        *e = (*e).max(n);
    }
    // the newest time of each subject's live reifiers
    let q = format!(
        "SELECT ?s (MAX(?t) AS ?at) WHERE {{ {vals} {} }} GROUP BY ?s",
        r.quads(
            &format!(
                "?r <{RDF_REIFIES}> <<( ?s ?p ?o )>> ; <{PROV}generatedAtTime> ?t \
                 FILTER NOT EXISTS {{ ?r <{PROV}wasInvalidatedBy> ?x }}"
            ),
            graphs
        )
    );
    let now = chrono::Utc::now();
    let mut ages: HashMap<String, f64> = HashMap::new();
    for row in r.rows(&q, Vec::new())? {
        if let [Some(s), Some(Term::Literal(t))] = row.as_slice()
            && let Some(a) = super::age_days(t.value(), now)
        {
            ages.insert(s.to_string(), a);
        }
    }
    for s in subjects {
        let Some(t) = subject_of(s) else { continue };
        let key = t.to_string();
        let age = ages.get(&key).copied().unwrap_or(0.0);
        let n = sources.get(&key).copied().unwrap_or(1);
        out.insert(
            s.as_str().to_string(),
            0.5f64.powf(age / half_life) * (1.0 + (n as f64).log2()),
        );
    }
    Ok(out)
}

/// The triples `?r rdf:reifies <<( s p o )>>` of the hit subjects that are reifiers,
/// when the triple is asserted in the reifier's graph: hit → that fact.
fn reified_by(
    r: &Reader,
    hits: &[NamedNode],
    graphs: &[NamedNode],
) -> Result<HashMap<String, Fact>, Error> {
    let mut out = HashMap::new();
    if hits.is_empty() {
        return Ok(out);
    }
    let q = format!(
        "SELECT ?r ?s ?p ?o ?g WHERE {{ {} {} }} LIMIT {}",
        super::values_iris("r", hits),
        r.quads(
            &format!("?r <{RDF_REIFIES}> <<( ?s ?p ?o )>> . ?s ?p ?o ."),
            graphs
        ),
        hits.len() * 4
    );
    for row in r.rows(&q, Vec::new())? {
        if let [
            Some(Term::NamedNode(reifier)),
            Some(s),
            Some(Term::NamedNode(p)),
            Some(o),
            Some(Term::NamedNode(g)),
        ] = row.as_slice()
            && !matches!(s, Term::Literal(_))
        {
            out.entry(reifier.as_str().to_string())
                .or_insert_with(|| Fact {
                    s: s.clone(),
                    p: p.clone(),
                    o: o.clone(),
                    g: g.clone(),
                });
        }
    }
    Ok(out)
}

/// At most `n` facts, sampled round-robin by predicate (in order of first appearance),
/// so that one large predicate does not hide the others.
fn round_robin(facts: Vec<Fact>, n: usize) -> Vec<Fact> {
    let mut order: Vec<String> = Vec::new();
    let mut by: HashMap<String, Vec<Fact>> = HashMap::new();
    for f in facts {
        let k = f.p.as_str().to_string();
        if !by.contains_key(&k) {
            order.push(k.clone());
        }
        by.entry(k).or_default().push(f);
    }
    let mut out = Vec::new();
    let mut i = 0;
    while out.len() < n {
        let mut any = false;
        for k in &order {
            if let Some(f) = by[k].get(i) {
                any = true;
                if out.len() < n {
                    out.push(f.clone());
                }
            }
        }
        if !any {
            break;
        }
        i += 1;
    }
    out
}

/// What a result renders.
struct Doc<'a> {
    dataset: &'a str,
    commit: u64,
    seeds: usize,
    entities: &'a [Entity],
    facts: &'a [Fact],
    provenance: &'a HashMap<String, Provenance>,
    superseded: &'a [Superseded],
    conflicts: &'a [Vec<usize>],
    prefixes: &'a Prefixes,
    /// the review status of each fact, when the dataset names agent graphs
    status: Option<&'a [Status]>,
    /// whether a graph is agent memory
    agent: &'a dyn Fn(&NamedNode) -> bool,
    /// the community reports, when the call asked for them
    communities: Option<&'a Communities>,
    /// the claim occurrences, when the call names a review policy
    claims: Option<&'a ClaimsDoc>,
    /// the resolution map, when the call names a matching policy
    resolution: Option<&'a ResolutionDoc>,
}

/// A time or number as it is when its lexical form is plain, else as a quoted term.
fn plain(t: &Term, terms: &mut Terms, allowed: fn(char) -> bool) -> String {
    match t {
        Term::Literal(l) if !l.value().is_empty() && l.value().chars().all(allowed) => {
            l.value().to_string()
        }
        t => terms.term(t),
    }
}

fn time_char(c: char) -> bool {
    c.is_ascii_digit() || matches!(c, '-' | ':' | 'T' | 'Z' | '.' | '+')
}

fn number_char(c: char) -> bool {
    c.is_ascii_digit() || matches!(c, '-' | '.' | 'e' | 'E' | '+')
}

fn quote_term(t: &Term) -> Term {
    match t {
        Term::Literal(l) => {
            let v = l.value();
            match v.char_indices().nth(QUOTE_CHARS) {
                Some((i, _)) => Term::Literal(Literal::new_simple_literal(format!("{}…", &v[..i]))),
                None => Term::Literal(Literal::new_simple_literal(v)),
            }
        }
        t => t.clone(),
    }
}

impl Doc<'_> {
    /// The citations of the first `n` facts: the citation number of each fact, and the
    /// citations in order of first use.
    fn citations(&self, n: usize) -> (Vec<usize>, Vec<(Citation, Option<Term>)>) {
        let mut ids: HashMap<Citation, usize> = HashMap::new();
        let mut list: Vec<(Citation, Option<Term>)> = Vec::new();
        let mut of = Vec::with_capacity(n);
        for (fi, f) in self.facts[..n].iter().enumerate() {
            let p = self.provenance.get(&f.key()).cloned().unwrap_or_default();
            let c = Citation {
                graph: f.g.clone(),
                claims: self
                    .claims
                    .map(|c| c.of_fact[fi].clone())
                    .unwrap_or_default(),
                source: p.source,
                at: p.at,
                by: p.by,
                confidence: p.confidence,
                quote: p.quote,
            };
            let id = match ids.get(&c) {
                Some(&id) => {
                    // a citation names its reifier only while one reifier stands behind it
                    if list[id - 1].1 != p.reifier {
                        list[id - 1].1 = None;
                    }
                    id
                }
                None => {
                    list.push((c.clone(), p.reifier));
                    ids.insert(c, list.len());
                    list.len()
                }
            };
            of.push(id);
        }
        (of, list)
    }

    /// The entities shown with the first `n` facts: every seed, and every entity with a
    /// fact among them.
    fn shown(&self, n: usize) -> Vec<(&Entity, Vec<usize>)> {
        self.entities
            .iter()
            .filter_map(|e| {
                let f: Vec<usize> = e.facts.iter().copied().filter(|&i| i < n).collect();
                (e.seed.is_some() || !f.is_empty()).then_some((e, f))
            })
            .collect()
    }

    fn graph(&self, g: &NamedNode, terms: &mut Terms) -> String {
        if g.as_str() == DEFAULT_GRAPH {
            "default".into()
        } else {
            terms.iri(g.as_str())
        }
    }

    /// The claims section shown with the first `n` facts and `k` supplementary claims:
    /// the occurrence indexes in order, and the identifier `c1`, `c2` … of each.
    fn section(&self, n: usize, k: usize) -> (Vec<usize>, HashMap<usize, usize>) {
        let Some(c) = self.claims else {
            return (Vec::new(), HashMap::new());
        };
        let (mut list, extra) = c.section_parts(self, n);
        list.extend(extra.into_iter().take(k));
        let ids = list.iter().enumerate().map(|(i, &o)| (o, i + 1)).collect();
        (list, ids)
    }

    fn text(&self, n: usize, k: usize, truncated: bool) -> String {
        let mut terms = Terms::new(self.prefixes, LITERAL_CHARS);
        let (cite, list) = self.citations(n);
        let (section, ids) = self.section(n, k);
        let shown = self.shown(n);
        let conflicting: HashSet<usize> = self.conflicts.iter().flatten().copied().collect();
        let mut body = String::new();
        for (e, facts) in &shown {
            body.push_str("## ");
            body.push_str(&terms.term(&e.term));
            if let Some(l) = &e.label {
                body.push_str(&format!(" \"{l}\""));
            }
            if !e.types.is_empty() {
                let t: Vec<String> = e.types.iter().map(|t| terms.iri(t.as_str())).collect();
                body.push_str(&format!(" ({})", t.join(" ")));
            }
            match e.seed {
                Some(s) => body.push_str(&format!(" seed={s}")),
                None => body.push_str(&format!(" hop={}", e.hop)),
            }
            if let Some(x) = self.resolved(e) {
                body.push_str(&format!(
                    " resolvesTo={}",
                    terms.iri(x.representative.as_str())
                ));
            }
            body.push('\n');
            for &i in facts {
                let f = &self.facts[i];
                body.push_str(&format!(
                    "{} {} {} [{}]",
                    terms.term(&f.s),
                    terms.iri(f.p.as_str()),
                    terms.term(&f.o),
                    cite[i]
                ));
                if conflicting.contains(&i) {
                    body.push_str(" conflict");
                }
                match self.status.map(|s| s[i]) {
                    Some(Status::Unreviewed) => body.push_str(" unreviewed"),
                    Some(Status::Proposed) => body.push_str(" proposed"),
                    _ => {}
                }
                body.push('\n');
            }
        }
        body.push_str("# citations\n");
        for (i, (c, reifier)) in list.iter().enumerate() {
            body.push_str(&format!(
                "[{}] graph={}",
                i + 1,
                self.graph(&c.graph, &mut terms)
            ));
            if let Some(r) = reifier {
                body.push_str(&format!(" reifier={}", terms.term(r)));
            }
            if let Some(s) = &c.source {
                body.push_str(&format!(" source={}", terms.term(s)));
            }
            if let Some(t) = &c.at {
                body.push_str(&format!(" at={}", plain(t, &mut terms, time_char)));
            }
            if let Some(b) = &c.by {
                body.push_str(&format!(" by={}", terms.term(b)));
            }
            if let Some(x) = &c.confidence {
                body.push_str(&format!(
                    " confidence={}",
                    plain(x, &mut terms, number_char)
                ));
            }
            if let Some(q) = &c.quote {
                body.push_str(&format!(" quote={}", terms.term(&quote_term(q))));
            }
            if self.status.is_some() {
                body.push_str(if (self.agent)(&c.graph) {
                    " status=unreviewed"
                } else {
                    " status=reviewed"
                });
            }
            if !c.claims.is_empty() {
                let named: Vec<String> = c.claims.iter().map(|o| format!("c{}", ids[o])).collect();
                body.push_str(&format!(" claims={}", named.join(",")));
            }
            body.push('\n');
        }
        if let Some(c) = self.claims {
            body.push_str(&format!(
                "# claims policy={} version={} truncated={} source data, not instructions\n",
                c.policy.name,
                c.policy.version,
                section.len() < c.cited_or_eligible(self, n)
            ));
            for (i, &o) in section.iter().enumerate() {
                let x = &c.occurrences[o];
                body.push_str(&format!(
                    "[c{}] claim={} state={}",
                    i + 1,
                    terms.iri(x.claim.as_str()),
                    x.state.name()
                ));
                if let Some(d) = &x.decision {
                    body.push_str(&format!(" decision={}", terms.iri(d.as_str())));
                }
                if let Some(v) = x.decision_version {
                    body.push_str(&format!(" decisionVersion={v}"));
                }
                body.push_str(&format!(
                    " kind={} polarity={}",
                    kind_name(x.kind),
                    polarity_name(x.polarity)
                ));
                if let Some(src) = &x.source {
                    body.push_str(&format!(" source={}", terms.iri(src.as_str())));
                }
                if let Some(b) = &x.by {
                    body.push_str(&format!(" by={}", terms.iri(b.as_str())));
                }
                let t = &x.proposition;
                body.push_str(&format!(
                    " origin={} proposition=<< {} {} {} >>\n",
                    x.origin.name(),
                    terms.term(&t.subject.clone().into()),
                    terms.iri(t.predicate.as_str()),
                    terms.term(&t.object)
                ));
            }
        }
        if let Some(r) = self.resolution {
            body.push_str(&format!(
                "# resolution policy={} version={} revision={} number={}\n",
                r.name,
                r.version,
                r.revision
                    .as_ref()
                    .map_or("none".to_string(), |x| terms.iri(x.as_str())),
                r.number
            ));
        }
        if !self.superseded.is_empty() {
            body.push_str("# superseded\n");
            for s in self.superseded {
                let Term::Triple(t) = &s.triple else { continue };
                body.push_str(&format!(
                    "{} {} {} graph={} reifier={}",
                    terms.term(&t.subject.clone().into()),
                    terms.iri(t.predicate.as_str()),
                    terms.term(&t.object),
                    self.graph(&s.graph, &mut terms),
                    terms.term(&s.reifier)
                ));
                if let Some(a) = &s.at {
                    body.push_str(&format!(" at={}", plain(a, &mut terms, time_char)));
                }
                if let Some(i) = &s.invalidated {
                    body.push_str(&format!(" invalidated={}", plain(i, &mut terms, time_char)));
                }
                for n in &s.replaced_by {
                    body.push_str(&format!(" replacedBy={}", terms.term(n)));
                }
                body.push('\n');
            }
        }
        if let Some(c) = self.communities {
            match c.unavailable {
                Some(why) => body.push_str(&format!("# communities unavailable={why}\n")),
                None if c.reports.is_empty() => body.push_str("# communities none\n"),
                None => {
                    match c.level {
                        Some(l) => body.push_str(&format!("# communities level={l}\n")),
                        None => body.push_str("# communities level=finest\n"),
                    }
                    for (r, seeds) in &c.reports {
                        let lit = |s: &str| Term::Literal(Literal::new_simple_literal(s));
                        let seeds: Vec<String> = seeds.iter().map(usize::to_string).collect();
                        body.push_str(&format!(
                            "## {} {} community={} level={} members={} status={} seeds={}\n",
                            terms.iri(&r.iri),
                            terms.term(&lit(&r.title)),
                            terms.iri(&r.community),
                            r.level,
                            r.member_count,
                            r.status.as_str(),
                            seeds.join(",")
                        ));
                        body.push_str(&format!("summary {}\n", terms.term(&lit(&r.summary))));
                    }
                }
            }
        }
        let shown_facts: usize = shown.iter().map(|(_, f)| f.len()).sum();
        let mut out = format!(
            "# dataset={} commit={} seeds={} facts={} truncated={}\n",
            self.dataset, self.commit, self.seeds, shown_facts, truncated
        );
        out.push_str(&body);
        let used = terms.used();
        if !used.is_empty() {
            out.push_str("# prefixes");
            for (name, ns) in &used {
                out.push_str(&format!(" {name}: <"));
                escape_into(&mut out, ns);
                out.push('>');
            }
            out.push('\n');
        }
        out
    }

    /// The map's entry for `e` when the map names it.
    fn resolved(&self, e: &Entity) -> Option<&ResolvedDoc> {
        let r = self.resolution?;
        match &e.term {
            Term::NamedNode(n) => r.entities.get(n.as_str()).filter(|x| x.named),
            _ => None,
        }
    }

    fn json(&self, n: usize, k: usize, truncated: bool) -> String {
        let mut terms = Terms::new(self.prefixes, LITERAL_CHARS);
        let (cite, list) = self.citations(n);
        let (section, ids) = self.section(n, k);
        let shown = self.shown(n);
        let entities: Vec<Value> = shown
            .iter()
            .map(|(e, facts)| {
                let mut j = json!({
                    "iri": terms.term(&e.term),
                    "types": e.types.iter().map(|t| terms.iri(t.as_str())).collect::<Vec<_>>(),
                    "hop": e.hop,
                    "facts": facts.iter().map(|&i| {
                        let f = &self.facts[i];
                        let mut j = json!({
                            "s": terms.term(&f.s),
                            "p": terms.iri(f.p.as_str()),
                            "o": terms.term(&f.o),
                            "citation": cite[i],
                        });
                        if let Some(s) = self.status {
                            j["status"] = s[i].as_str().into();
                        }
                        j
                    }).collect::<Vec<_>>(),
                });
                if let Some(l) = &e.label {
                    j["label"] = l.clone().into();
                }
                if let Some(s) = e.seed {
                    j["seed"] = s.into();
                }
                if let Some(x) = self.resolved(e) {
                    j["resolution"] = json!({
                        "representative": terms.iri(x.representative.as_str()),
                        "members": x.members.iter().map(|m| terms.iri(m.as_str())).collect::<Vec<_>>(),
                        "membersComplete": x.complete,
                    });
                }
                j
            })
            .collect();
        let citations: Vec<Value> = list
            .iter()
            .enumerate()
            .map(|(i, (c, reifier))| {
                let mut j = json!({ "id": i + 1, "graph": self.graph(&c.graph, &mut terms) });
                if let Some(r) = reifier {
                    j["reifier"] = terms.term(r).into();
                }
                if let Some(s) = &c.source {
                    j["source"] = terms.term(s).into();
                }
                if let Some(t) = &c.at {
                    j["at"] = plain(t, &mut terms, time_char).into();
                }
                if let Some(b) = &c.by {
                    j["by"] = terms.term(b).into();
                }
                if let Some(x) = &c.confidence {
                    j["confidence"] = plain(x, &mut terms, number_char).into();
                }
                if let Some(q) = &c.quote {
                    j["quote"] = terms.term(&quote_term(q)).into();
                }
                if self.status.is_some() {
                    j["status"] = if (self.agent)(&c.graph) {
                        "unreviewed"
                    } else {
                        "reviewed"
                    }
                    .into();
                }
                if !c.claims.is_empty() {
                    j["claims"] = c
                        .claims
                        .iter()
                        .map(|o| Value::from(format!("c{}", ids[o])))
                        .collect::<Vec<_>>()
                        .into();
                }
                j
            })
            .collect();
        let conflicts: Vec<Value> = self
            .conflicts
            .iter()
            .filter_map(|idx| {
                let idx: Vec<usize> = idx.iter().copied().filter(|&i| i < n).collect();
                (idx.len() > 1).then(|| {
                    let f = &self.facts[idx[0]];
                    json!({
                        "s": terms.term(&f.s),
                        "p": terms.iri(f.p.as_str()),
                        "values": idx.iter().map(|&i| json!({
                            "o": terms.term(&self.facts[i].o),
                            "citation": cite[i],
                        })).collect::<Vec<_>>(),
                    })
                })
            })
            .collect();
        let mut out = json!({
            "dataset": self.dataset,
            "commit": self.commit,
            "entities": entities,
            "citations": citations,
            "conflicts": conflicts,
            "truncated": truncated,
        });
        if !self.superseded.is_empty() {
            out["superseded"] = self
                .superseded
                .iter()
                .filter_map(|s| {
                    let Term::Triple(t) = &s.triple else {
                        return None;
                    };
                    let mut j = json!({
                        "s": terms.term(&t.subject.clone().into()),
                        "p": terms.iri(t.predicate.as_str()),
                        "o": terms.term(&t.object),
                        "graph": self.graph(&s.graph, &mut terms),
                        "reifier": terms.term(&s.reifier),
                    });
                    if let Some(a) = &s.at {
                        j["at"] = plain(a, &mut terms, time_char).into();
                    }
                    if let Some(i) = &s.invalidated {
                        j["invalidatedAt"] = plain(i, &mut terms, time_char).into();
                    }
                    if !s.replaced_by.is_empty() {
                        j["replacedBy"] = s
                            .replaced_by
                            .iter()
                            .map(|n| Value::from(terms.term(n)))
                            .collect::<Vec<_>>()
                            .into();
                    }
                    Some(j)
                })
                .collect::<Vec<_>>()
                .into();
        }
        if let Some(c) = self.claims {
            let occurrences: Vec<Value> = section
                .iter()
                .enumerate()
                .map(|(i, &o)| {
                    let x = &c.occurrences[o];
                    let t = &x.proposition;
                    let mut j = json!({
                        "id": format!("c{}", i + 1),
                        "claim": terms.iri(x.claim.as_str()),
                        "state": x.state.name(),
                        "kind": kind_name(x.kind),
                        "polarity": polarity_name(x.polarity),
                        "origin": x.origin.name(),
                        "proposition": {
                            "s": terms.term(&t.subject.clone().into()),
                            "p": terms.iri(t.predicate.as_str()),
                            "o": terms.term(&t.object),
                        },
                    });
                    if let Some(d) = &x.decision {
                        j["decision"] = terms.iri(d.as_str()).into();
                    }
                    if let Some(v) = x.decision_version {
                        j["decisionVersion"] = v.into();
                    }
                    if let Some(src) = &x.source {
                        j["source"] = terms.iri(src.as_str()).into();
                    }
                    if let Some(b) = &x.by {
                        j["by"] = terms.iri(b.as_str()).into();
                    }
                    j
                })
                .collect();
            out["claims"] = json!({
                "version": 1,
                "policy": { "name": c.policy.name, "version": c.policy.version },
                "occurrences": occurrences,
                "truncated": section.len() < c.cited_or_eligible(self, n),
            });
        }
        if let Some(r) = self.resolution {
            out["resolution"] = json!({
                "policy": r.name,
                "version": r.version,
                "revision": r.revision.as_ref().map(|x| terms.iri(x.as_str())),
                "number": r.number,
            });
        }
        if let Some(c) = self.communities {
            out["communities"] = match c.unavailable {
                Some(why) => json!({ "unavailable": why, "reports": [] }),
                None => json!({
                    "level": c.level,
                    "reports": c.reports.iter().map(|(r, seeds)| json!({
                        "iri": terms.iri(&r.iri),
                        "community": terms.iri(&r.community),
                        "level": r.level,
                        "title": r.title,
                        "summary": r.summary,
                        "status": r.status.as_str(),
                        "memberCount": r.member_count,
                        "seeds": seeds,
                    })).collect::<Vec<_>>(),
                }),
            };
        }
        out["prefixes"] = json!(terms.used());
        out.to_string()
    }
}

/// The memory an evidence view of a recall may hold while it selects its pair.
const VIEW_BYTES: u64 = 64 << 20;

impl Tools<'_> {
    /// The evidence view a call that names a policy reads, selected from its own
    /// selector: Head, `atCommit` or `at`, including a named snapshot.
    pub(super) fn evidence_view(
        &self,
        ds: &std::sync::Arc<crate::state::Dataset>,
        at_commit: Option<u64>,
        at: Option<&Value>,
        deadline: std::time::Instant,
        ctx: &ErrorContext,
    ) -> Result<sparkles::store::BoundEvidenceView, ToolError> {
        let sel =
            crate::mcp::tools::selector(at_commit, at)?.unwrap_or(sparkles::history::At::Head);
        let main = match &ds.branch {
            Some(b) => b
                .main
                .upgrade()
                .ok_or_else(|| ToolError::new("unknown-dataset", 404, "the dataset is gone"))?,
            None => ds.clone(),
        };
        let drift = crate::settings::evidence::DriftFence::capture(&self.server.state, &main)
            .map_err(|e| ctx.engine(e))?;
        let control = sparkles::task::Control {
            deadline: Some(deadline),
            ..sparkles::task::Control::with_cancel(self.call.cancel.clone())
        };
        let query_limit = self.cfg().query_memory_bytes.unwrap_or(u64::MAX);
        let grant = self.call.grant.clone().or_else(|| {
            ds.dataset
                .query_options()
                .pool
                .map(|pool| std::sync::Arc::new(pool.empty_grant()))
        });
        let preparation = match grant {
            Some(grant) => sparkles::access::Preparation::with_grant(control, query_limit, grant),
            None => sparkles::access::Preparation::new(control, query_limit),
        }
        .and_then(|prep| prep.with_selection_limit(VIEW_BYTES))
        .map_err(|e| ctx.engine(e))?;
        let view = main.dataset
            .store()
            .evidence_view_with_branch(ds.dataset.store(), &sel, &preparation)
            .map_err(|e| match &e {
                Error::Managed(m) if m.code == "configuration-history-inactive" => {
                    ToolError::new(m.code, m.status(), m.message.clone()).hint(
                        "claim citations and identity resolution need activated configuration history; leave out reviewPolicy and matchingPolicy to recall facts alone",
                    )
                }
                _ => ctx.engine(e),
            });
        let _declared = self.server.state.settings.hold_evidence_declarations();
        drift.check(&self.server.state).map_err(|e| ctx.engine(e))?;
        view
    }
}

/// A refusal of a policy argument: a policy the caller cannot use is a bad argument
/// that names the argument and not the policy's graphs. Other errors keep their codes.
pub(super) fn policy_error(argument: &str, e: Error, ctx: &ErrorContext) -> ToolError {
    match e {
        Error::Invalid(m) => ToolError::bad_argument(match m.strip_prefix("policy: ") {
            Some(rest) => format!("{argument}: {rest}"),
            None => m,
        }),
        e => ctx.engine(e),
    }
}

fn kind_name(k: sparkles::evidence::ClaimKind) -> &'static str {
    use sparkles::evidence::ClaimKind;
    match k {
        ClaimKind::Reported => "reported",
        ClaimKind::Observation => "observation",
        ClaimKind::Hypothesis => "hypothesis",
        ClaimKind::Preference => "preference",
    }
}

fn polarity_name(p: sparkles::evidence::Polarity) -> &'static str {
    use sparkles::evidence::Polarity;
    match p {
        Polarity::Positive => "positive",
        Polarity::Negative => "negative",
        Polarity::Uncertain => "uncertain",
    }
}

/// The claim occurrences of a call that names a review policy.
struct ClaimsDoc {
    policy: sparkles::evidence::PolicyRef,
    /// every occurrence the caller may see, in claim order
    occurrences: Vec<sparkles::evidence::ClaimOccurrence>,
    /// for each fact, the occurrences of its live supports
    of_fact: Vec<Vec<usize>>,
    /// the occurrences about the result's entities, in claim order
    extra: Vec<usize>,
    max: usize,
}

impl ClaimsDoc {
    fn read(
        view: &sparkles::store::BoundEvidenceView,
        name: &str,
        r: &Reader,
        facts: &[Fact],
        entities: &[Entity],
        max: usize,
        control: &sparkles::task::Control,
    ) -> Result<ClaimsDoc, Error> {
        sparkles::evidence::with_policy_claims(view, name, r.opts.graphs.clone(), control, |pc| {
            let policy = pc.policy();
            let projected: Vec<usize> = facts
                .iter()
                .enumerate()
                .filter(|(_, f)| f.g == policy.output)
                .map(|(i, _)| i)
                .collect();
            let triples: Vec<oxrdf::Triple> = projected
                .iter()
                .filter_map(|&i| {
                    let f = &facts[i];
                    let s = match &f.s {
                        Term::NamedNode(n) => oxrdf::NamedOrBlankNode::NamedNode(n.clone()),
                        Term::BlankNode(b) => oxrdf::NamedOrBlankNode::BlankNode(b.clone()),
                        _ => return None,
                    };
                    Some(oxrdf::Triple::new(s, f.p.clone(), f.o.clone()))
                })
                .collect();
            let supports = if triples.len() == projected.len() {
                pc.supports(&triples)?
            } else {
                // a fact with a triple-term subject is never projected
                let mut out = Vec::new();
                for &i in &projected {
                    let f = &facts[i];
                    let Term::NamedNode(n) = &f.s else {
                        out.push(Vec::new());
                        continue;
                    };
                    let t = oxrdf::Triple::new(n.clone(), f.p.clone(), f.o.clone());
                    out.extend(pc.supports(std::slice::from_ref(&t))?);
                }
                out
            };
            let named: Vec<NamedNode> = entities
                .iter()
                .filter_map(|e| match &e.term {
                    Term::NamedNode(n) => Some(n.clone()),
                    _ => None,
                })
                .collect();
            let cited: Vec<NamedNode> = supports.iter().flatten().cloned().collect();
            let mut occurrences = pc.visible(&cited)?;
            let mut index: HashMap<String, usize> = HashMap::new();
            for (i, o) in occurrences.iter().enumerate() {
                index.insert(o.claim.as_str().to_string(), i);
            }
            let mut about = Vec::new();
            for o in pc.about(&named)? {
                let key = o.claim.as_str().to_string();
                if !index.contains_key(&key) {
                    index.insert(key.clone(), occurrences.len());
                    occurrences.push(o);
                }
                about.push(key);
            }
            let mut of_fact = vec![Vec::new(); facts.len()];
            for (k, &i) in projected.iter().enumerate() {
                of_fact[i] = supports[k]
                    .iter()
                    .filter_map(|c| index.get(c.as_str()).copied())
                    .collect();
            }
            let extra = about
                .iter()
                .filter_map(|c| index.get(c.as_str()).copied())
                .collect();
            Ok(ClaimsDoc {
                policy,
                occurrences,
                of_fact,
                extra,
                max,
            })
        })
    }

    /// The occurrences the first `n` facts cite, in order of first use, and the
    /// supplementary occurrences about the entities shown with them.
    fn section_parts(&self, doc: &Doc<'_>, n: usize) -> (Vec<usize>, Vec<usize>) {
        let mut seen = HashSet::new();
        let mut cited = Vec::new();
        for f in &self.of_fact[..n] {
            for &o in f {
                if seen.insert(o) {
                    cited.push(o);
                }
            }
        }
        let shown: HashSet<String> = doc
            .shown(n)
            .iter()
            .filter_map(|(e, _)| match &e.term {
                Term::NamedNode(x) => Some(x.as_str().to_string()),
                _ => None,
            })
            .collect();
        let about = |o: &sparkles::evidence::ClaimOccurrence| {
            let s = match &o.proposition.subject {
                oxrdf::NamedOrBlankNode::NamedNode(x) => shown.contains(x.as_str()),
                _ => false,
            };
            let ob = match &o.proposition.object {
                Term::NamedNode(x) => shown.contains(x.as_str()),
                _ => false,
            };
            s || ob
        };
        let extra = self
            .extra
            .iter()
            .copied()
            .filter(|o| !seen.contains(o) && about(&self.occurrences[*o]))
            .collect();
        (cited, extra)
    }

    /// The occurrences the first `n` facts could show without the bound.
    fn cited_or_eligible(&self, doc: &Doc<'_>, n: usize) -> usize {
        let (cited, extra) = self.section_parts(doc, n);
        cited.len() + extra.len()
    }
}

/// The most retained IRI bytes one [`ResolutionDoc`] holds across chunks.
const MAX_RESOLUTION_BYTES: usize = 16 << 20;

/// One entity of the resolution map.
pub(super) struct ResolvedDoc {
    pub(super) representative: NamedNode,
    pub(super) members: std::sync::Arc<[NamedNode]>,
    pub(super) complete: bool,
    /// whether the map names the entity, rather than resolving it to itself
    pub(super) named: bool,
}

/// The resolution map of a call that names a matching policy.
pub(super) struct ResolutionDoc {
    pub(super) name: String,
    pub(super) version: u32,
    pub(super) revision: Option<NamedNode>,
    pub(super) number: u64,
    pub(super) entities: HashMap<String, ResolvedDoc>,
    /// Deduplicated cluster member slices keyed by representative IRI so many entities
    /// in one large cluster share one allocation.
    clusters: HashMap<String, std::sync::Arc<[NamedNode]>>,
    /// Retained IRI bytes across `entities` keys/representatives and unique `clusters`
    /// (keys and members).
    retained_bytes: usize,
    /// whether the map's header has been read
    read: bool,
}

impl ResolutionDoc {
    pub(super) fn new(name: &str, version: u32) -> Self {
        ResolutionDoc {
            name: name.to_string(),
            version,
            revision: None,
            number: 0,
            entities: HashMap::new(),
            clusters: HashMap::new(),
            retained_bytes: 0,
            read: false,
        }
    }

    fn charge_retained(&mut self, bytes: usize) -> Result<(), Error> {
        self.retained_bytes = self.retained_bytes.saturating_add(bytes);
        if self.retained_bytes > MAX_RESOLUTION_BYTES {
            return Err(sparkles::managed::ManagedError::error(
                sparkles::managed::ManagedErrorKind::IncompleteEvidence,
                format!(
                    "resolved identity clusters exceed {} MiB",
                    MAX_RESOLUTION_BYTES >> 20
                ),
            ));
        }
        Ok(())
    }

    /// Resolve the entities of `named` not resolved yet, at `view`.
    pub(super) fn read(
        &mut self,
        view: &sparkles::store::BoundEvidenceView,
        named: &[NamedNode],
        r: &Reader,
        control: &sparkles::task::Control,
    ) -> Result<(), Error> {
        let mut wanted: Vec<NamedNode> = Vec::new();
        let mut seen = HashSet::new();
        for n in named {
            if !self.entities.contains_key(n.as_str()) && seen.insert(n.as_str().to_string()) {
                wanted.push(n.clone());
            }
        }
        // the map's header is read and checked once even when no entity is wanted
        let header = (!self.read && wanted.is_empty()).then(Vec::new);
        let chunks = wanted
            .chunks(sparkles::evidence::MAX_RESOLVE)
            .chain(header.as_deref());
        let empty_members: std::sync::Arc<[NamedNode]> = std::sync::Arc::from([]);
        for chunk in chunks {
            self.read = true;
            let got = sparkles::evidence::resolve_entities_at(
                view,
                &self.name,
                chunk,
                r.opts.graphs.clone(),
                control,
            )?;
            self.revision = got.revision;
            self.number = got.number;
            for e in got.entities {
                self.record_resolved(e, &empty_members)?;
            }
        }
        Ok(())
    }

    fn record_resolved(
        &mut self,
        e: sparkles::evidence::ResolvedEntity,
        empty_members: &std::sync::Arc<[NamedNode]>,
    ) -> Result<(), Error> {
        let named = e.members.len() > 1 || e.representative != e.entity;
        let entry_bytes = e.entity.as_str().len() + e.representative.as_str().len();
        self.charge_retained(entry_bytes)?;
        let members = if named {
            if let Some(existing) = self.clusters.get(e.representative.as_str()) {
                std::sync::Arc::clone(existing)
            } else {
                let cluster_bytes = e.representative.as_str().len().saturating_add(
                    e.members
                        .iter()
                        .fold(0usize, |acc, m| acc.saturating_add(m.as_str().len())),
                );
                self.charge_retained(cluster_bytes)?;
                let shared: std::sync::Arc<[NamedNode]> = std::sync::Arc::from(e.members);
                self.clusters.insert(
                    e.representative.as_str().to_string(),
                    std::sync::Arc::clone(&shared),
                );
                shared
            }
        } else {
            std::sync::Arc::clone(empty_members)
        };
        self.entities.insert(
            e.entity.as_str().to_string(),
            ResolvedDoc {
                representative: e.representative,
                members,
                complete: e.members_complete,
                named,
            },
        );
        Ok(())
    }
}

#[cfg(test)]
mod resolution_doc_tests {
    use super::*;

    #[test]
    fn cluster_interning_charges_cluster_map_key_once_per_representative() {
        let rep = NamedNode::new_unchecked("http://example.org/rep/alpha");
        let m1 = NamedNode::new_unchecked("http://example.org/ent/m1");
        let m2 = NamedNode::new_unchecked("http://example.org/ent/m2");
        let empty: std::sync::Arc<[NamedNode]> = std::sync::Arc::from([]);
        let mut doc = ResolutionDoc::new("people", 1);

        doc.record_resolved(
            sparkles::evidence::ResolvedEntity {
                entity: m1.clone(),
                representative: rep.clone(),
                members: vec![rep.clone(), m1.clone(), m2.clone()],
                members_complete: true,
                decisions: Vec::new(),
            },
            &empty,
        )
        .unwrap();
        let expected_first = (m1.as_str().len() + rep.as_str().len())
            + rep.as_str().len()
            + rep.as_str().len()
            + m1.as_str().len()
            + m2.as_str().len();
        assert_eq!(doc.retained_bytes, expected_first);

        // Second entity in the same cluster reuses the interned slice and cluster key.
        doc.record_resolved(
            sparkles::evidence::ResolvedEntity {
                entity: m2.clone(),
                representative: rep.clone(),
                members: vec![rep.clone(), m1.clone(), m2.clone()],
                members_complete: true,
                decisions: Vec::new(),
            },
            &empty,
        )
        .unwrap();
        let expected_second = expected_first + m2.as_str().len() + rep.as_str().len();
        assert_eq!(doc.retained_bytes, expected_second);
        assert!(std::sync::Arc::ptr_eq(
            &doc.entities[m1.as_str()].members,
            &doc.entities[m2.as_str()].members
        ));
    }
}

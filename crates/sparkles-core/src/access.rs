//! Graph-level access: which graphs of a dataset a request may read and write.
//!
//! A [`GraphAccess`] is the view of one request. Queries see only the graphs of
//! [`GraphAccess::read`] (the planner intersects the query's RDF dataset with them),
//! and a write transaction refuses to insert or delete a quad outside
//! [`GraphAccess::write`]. Rules match graph names, never data, so every decision is
//! the same whether or not a hidden graph exists or holds a quad.
//!
//! A view may also carry [`TripleRules`]: protections that hide some triples of the
//! graphs it reads (see [`triples`]). Reads then see a masked snapshot, which holds the
//! hidden quads as extra deletions, so every scan, count and index of the engine sees
//! only the visible triples.

pub mod authority;
mod contain;
pub mod contract;
#[doc(hidden)]
pub mod preparation;
pub mod triples;
pub use contain::Gap;
pub use contract::{
    ActiveGrants, AuthorizedTarget, BitemporalSelection, BranchPin, CompletenessStatus,
    FallbackKind, FallbackNotice, GrantOperation, PartialNotice, PartialReason, PinnedCoordinates,
    StatePin, TemporalVerdict, ValidTimeSelection, VerdictPolicy, compose_graph_access,
    evaluate_validity, intersect_graphs, parse_rfc3339_ms, prepare_bounded_view,
};
pub(crate) use preparation::sort_by as sort_by_prepared;
pub(crate) use preparation::{
    Buffer as PreparationBuffer, Map as PreparationMap, Text as PreparationText,
};
pub use preparation::{Exemptions, Preparation, PreparedView, Reservation};
pub use triples::controlled::GuardRetention;
use triples::controlled::{Binding, Input};
pub use triples::{Caller, Limits, Mask, Protection, Rule, TripleRules};

use crate::error::{Error, Result};
use crate::id::{Id, Tag};
use crate::sparql::ctx::{DEFAULT_GRAPH_IRI, UNION_GRAPH_IRI};
use crate::store::Snapshot;
use oxrdf::Term;
use std::sync::Arc;

/// `*` matches any run (possibly empty) of characters; everything else matches itself.
pub fn glob(pattern: &str, name: &str) -> bool {
    let (p, n) = (pattern.as_bytes(), name.as_bytes());
    // iterative wildcard matching with backtracking to the last `*`
    let (mut i, mut j) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while j < n.len() {
        if i < p.len() && p[i] == b'*' {
            star = Some((i, j));
            i += 1;
        } else if i < p.len() && p[i] == n[j] {
            i += 1;
            j += 1;
        } else if let Some((si, sj)) = star {
            i = si + 1;
            j = sj + 1;
            star = Some((si, sj + 1));
        } else {
            return false;
        }
    }
    p[i..].iter().all(|&c| c == b'*')
}

/// A set of graphs given by name: the default graph, exact graph IRIs and IRI patterns
/// with `*`. Blank-node graph names are never in it, and the `protected` names are in
/// it only when listed exactly.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct GraphRule {
    pub default_graph: bool,
    /// graph IRIs (sorted)
    pub iris: Vec<String>,
    /// IRI patterns with `*` (sorted)
    pub patterns: Vec<String>,
    /// IRIs that patterns never match (the graph of materialized inferences)
    pub protected: Vec<String>,
    /// blank-node graph names are in the set
    pub blank_nodes: bool,
    /// IRI patterns with `*` that are never in the set, whatever else names them
    /// (made by [`Graphs::without_pattern`])
    pub excluded: Vec<String>,
    /// patterns whose graphs are in the set only when a guard exempts them, on top of
    /// every other rule (made by [`Graphs::guarded`])
    pub guards: Vec<GraphGuard>,
    /// Materialized triples require a proof over readable input quads (F18).
    pub supported_inferences: bool,
}

/// Snapshot identity recorded when an undecided [`GraphGuard`] is bound to a snapshot,
/// so checked read paths refuse applying that bound policy to another commit, dataset,
/// uncommitted view, or masked derivative.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct BoundSnapshot {
    dataset_id: uuid::Uuid,
    generation_uid: u64,
    commit: u64,
    mask_id: Option<u64>,
    /// `0` for committed unmasked cacheable snapshots (so two snapshots of the same
    /// committed state match); `snap.counts.uid()` for non-cacheable or masked views so
    /// the exact view matches while any other uncommitted view or derivative is refused.
    view_uid: u64,
}

impl BoundSnapshot {
    pub(crate) fn of(snap: &Snapshot) -> Self {
        let mask_id = snap.mask_id();
        let view_uid = if snap.cacheable && mask_id.is_none() {
            0
        } else {
            snap.counts.uid()
        };
        Self {
            dataset_id: snap.dataset_id,
            generation_uid: snap.generation.uid,
            commit: snap.commit,
            mask_id,
            view_uid,
        }
    }

    pub(crate) fn matches(&self, snap: &Snapshot) -> bool {
        self.dataset_id == snap.dataset_id
            && self.generation_uid == snap.generation.uid
            && self.commit == snap.commit
            && self.mask_id == snap.mask_id()
            && if self.view_uid == 0 {
                snap.cacheable
            } else {
                self.view_uid == snap.counts.uid()
            }
    }
}

/// Opaque cache identity of a cacheable, unmasked committed snapshot's content.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SnapshotContentKey {
    results_uid: u64,
    generation_uid: u64,
    commit: u64,
}

/// A scoped, non-escaping read handle passed to [`GuardDecision::exempt_controlled`].
///
/// Providers use this handle to inspect snapshot metadata and run controlled lookups
/// and scans under the active [`Preparation`] without receiving a cloneable `Snapshot`
/// or `Arc<Snapshot>` that could outlive the preparation's physical reservation.
///
/// ```compile_fail
/// use sparkles_core::access::GuardSnapshot;
/// use sparkles_core::store::Snapshot;
/// fn escape(view: &GuardSnapshot<'_>) -> Snapshot {
///     view.snapshot().clone()
/// }
/// ```
///
/// ```compile_fail
/// use sparkles_core::access::GuardSnapshot;
/// use sparkles_core::store::Snapshot;
/// use std::sync::Arc;
/// fn escape_arc(view: &GuardSnapshot<'_>) -> Arc<Snapshot> {
///     view.clone()
/// }
/// ```
pub struct GuardSnapshot<'a> {
    snap: &'a Snapshot,
}

impl<'a> GuardSnapshot<'a> {
    /// Wrap a borrowed snapshot in a scoped guard-read handle.
    pub fn new(snap: &'a Snapshot) -> Self {
        Self { snap }
    }

    /// Commit sequence reflected by this snapshot.
    pub fn commit(&self) -> u64 {
        self.snap.commit
    }

    /// Dataset family identity of this snapshot.
    pub fn dataset_id(&self) -> uuid::Uuid {
        self.snap.dataset_id
    }

    /// Process-unique generation identity of this snapshot.
    pub fn generation_uid(&self) -> u64 {
        self.snap.generation.uid
    }

    /// Whether this snapshot is a cacheable committed state.
    pub fn cacheable(&self) -> bool {
        self.snap.cacheable
    }

    /// Whether this snapshot carries a triple-level access mask.
    pub fn has_mask(&self) -> bool {
        self.snap.has_mask()
    }

    /// Cache key identifying a cacheable, unmasked committed snapshot's content.
    pub fn content_key(&self) -> Option<SnapshotContentKey> {
        (self.snap.cacheable && !self.snap.has_mask()).then(|| SnapshotContentKey {
            results_uid: self.snap.results.uid(),
            generation_uid: self.snap.generation.uid,
            commit: self.snap.commit,
        })
    }

    /// Look up an IRI's stored identifier under `preparation`.
    pub fn lookup_iri(&self, preparation: &Preparation, iri: &str) -> Result<Option<Id>> {
        preparation.lookup_iri(self.snap, iri)
    }

    /// Scan quads matching `prefix` on `perm` under `preparation`.
    pub fn scan(
        &self,
        preparation: &Preparation,
        perm: crate::index::Perm,
        prefix: &[u64],
        each: impl FnMut([Id; 4]) -> Result<bool>,
    ) -> Result<()> {
        preparation.scan(self.snap, perm, prefix, each)
    }

    /// Borrow an IRI directly from its dictionary key under the request budget.
    pub fn with_iri<R>(
        &self,
        preparation: &Preparation,
        id: Id,
        f: impl FnOnce(Option<&str>) -> Result<R>,
    ) -> Result<R> {
        preparation.with_iri(self.snap, id, f)
    }

    /// Decode a term ID into a scoped [`Term`] under `preparation`.
    pub fn with_term<R>(
        &self,
        preparation: &Preparation,
        id: Id,
        f: impl FnOnce(Option<&Term>) -> Result<R>,
    ) -> Result<R> {
        preparation.with_term(self.snap, id, f)
    }

    /// Whether `graph_iri` is a review-policy projection output graph on this snapshot
    /// or the snapshot's managed evidence configuration is unavailable (fail closed).
    pub fn is_evidence_output_or_unavailable(&self, graph_iri: &str) -> bool {
        self.snap.is_evidence_output_or_unavailable(graph_iri)
    }
}

/// Graphs a guard keeps out of a set, except those it exempts by exact IRI.
#[derive(Clone, Default, PartialEq, Eq, Hash)]
pub struct GraphGuard {
    /// an IRI pattern with `*`
    pub pattern: String,
    /// exact IRIs the guard lets through (sorted), once it is decided
    pub exempt: Vec<String>,
    /// what decides the exempt IRIs against the snapshot a request reads. While it is
    /// set the guard is undecided and lets nothing through, so a path that reads the
    /// view without [`GraphAccess::bound`] sees none of the guarded graphs.
    pub decide: Option<Decider>,
    /// snapshot identity this guard was bound against when an undecided decider ran
    pub(crate) bound_to: Option<BoundSnapshot>,
}

impl std::fmt::Debug for GraphGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GraphGuard")
            .field("pattern", &self.pattern)
            .field("exempt", &self.exempt)
            .field("decide", &self.decide)
            .finish()
    }
}

/// Decides which graphs of a guard's pattern a snapshot proves for one reader.
pub trait GuardDecision: Send + Sync {
    /// The exempt graph IRIs for `snap`.
    fn exempt(&self, snap: &Arc<Snapshot>) -> Vec<String>;

    /// Admit owned backing reachable through a nested guard. Nested rules keep
    /// the provider unresolved. This must describe its storage without deciding
    /// exemptions or changing the policy. The provider Arc and inline fields are
    /// already included. Opaque providers cannot be retained by bounded views.
    fn retain_controlled(&self, _retention: &mut GuardRetention<'_>) -> Result<()> {
        Err(Error::Unsupported(
            "guard provider does not support controlled retention".into(),
        ))
    }

    /// Prepare exemptions under the request's shared budget and controls.
    ///
    /// Providers receive a scoped [`GuardSnapshot`] that exposes controlled lookup and
    /// scan operations without a cloneable physical snapshot owner. Providers must
    /// reserve their temporary and returned storage before growing it and poll the same
    /// preparation through their work and lock waits. The default refuses without
    /// calling the uncontrolled compatibility method.
    fn exempt_controlled(
        &self,
        _snap: &GuardSnapshot<'_>,
        preparation: &Preparation,
    ) -> Result<Exemptions> {
        preparation.check()?;
        Err(Error::Unsupported(
            "guard provider does not support controlled view preparation".into(),
        ))
    }
}

/// A shared [`GuardDecision`], compared and hashed by identity.
#[derive(Clone)]
pub struct Decider(pub Arc<dyn GuardDecision>);

impl std::fmt::Debug for Decider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Decider")
    }
}

impl PartialEq for Decider {
    fn eq(&self, other: &Decider) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for Decider {}

impl std::hash::Hash for Decider {
    fn hash<H: std::hash::Hasher>(&self, h: &mut H) {
        (Arc::as_ptr(&self.0) as *const () as usize).hash(h)
    }
}

impl GraphGuard {
    /// A decided guard that keeps out graphs matching `pattern` except `exempt`.
    pub fn new(pattern: impl Into<String>, exempt: Vec<String>) -> Self {
        Self {
            pattern: pattern.into(),
            exempt,
            decide: None,
            bound_to: None,
        }
    }

    /// An undecided guard that keeps out graphs matching `pattern` until `decide`
    /// resolves its exemptions against a target snapshot.
    pub fn with_decider(pattern: impl Into<String>, decide: Decider) -> Self {
        Self {
            pattern: pattern.into(),
            exempt: Vec::new(),
            decide: Some(decide),
            bound_to: None,
        }
    }

    /// Whether the guard lets `iri` through.
    fn passes(&self, iri: &str) -> bool {
        !glob(&self.pattern, iri)
            || (self.decide.is_none()
                && self
                    .exempt
                    .binary_search_by(|x| x.as_str().cmp(iri))
                    .is_ok())
    }
}

impl GraphRule {
    /// A rule from names: `urn:x-arq:DefaultGraph` (or `default`) for the default graph,
    /// IRIs, and IRIs with `*`.
    pub fn new(names: impl IntoIterator<Item = impl AsRef<str>>, protected: &[&str]) -> GraphRule {
        let mut r = GraphRule {
            protected: protected.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        };
        for n in names {
            let n = n.as_ref();
            if n == DEFAULT_GRAPH_IRI || n == "default" {
                r.default_graph = true;
            } else if n.contains('*') {
                r.patterns.push(n.to_string());
            } else {
                r.iris.push(n.to_string());
            }
        }
        r.normalize();
        r
    }

    fn normalize(&mut self) {
        for v in [
            &mut self.iris,
            &mut self.patterns,
            &mut self.protected,
            &mut self.excluded,
        ] {
            v.sort_unstable();
            v.dedup();
        }
        for g in &mut self.guards {
            g.exempt.sort_unstable();
            g.exempt.dedup();
        }
        self.guards.sort_by(|a, b| {
            (&a.pattern, &a.exempt, a.bound_to).cmp(&(&b.pattern, &b.exempt, b.bound_to))
        });
        self.guards.dedup();
    }

    /// Add `other`'s graphs.
    pub fn extend(&mut self, other: &GraphRule) {
        self.supported_inferences |= other.supported_inferences;
        self.default_graph |= other.default_graph;
        self.blank_nodes |= other.blank_nodes;
        self.iris.extend(other.iris.iter().cloned());
        self.patterns.extend(other.patterns.iter().cloned());
        self.protected.extend(other.protected.iter().cloned());
        self.excluded.extend(other.excluded.iter().cloned());
        // a union keeps every guard of both sides, so it never admits more
        self.guards.extend(other.guards.iter().cloned());
        self.normalize();
    }

    /// Whether the named graph `iri` is in the set.
    pub fn matches_iri(&self, iri: &str) -> bool {
        self.matches_iri_with(iri, false)
    }

    /// [`matches_iri`](Self::matches_iri), with every undecided guard read as letting
    /// the graph through when `undecided_pass` is set.
    fn matches_iri_with(&self, iri: &str, undecided_pass: bool) -> bool {
        if self.excluded.iter().any(|p| glob(p, iri)) {
            return false;
        }
        if self
            .guards
            .iter()
            .any(|g| !(undecided_pass && g.decide.is_some()) && !g.passes(iri))
        {
            return false;
        }
        if self.iris.binary_search_by(|x| x.as_str().cmp(iri)).is_ok() {
            return true;
        }
        if self.protected.iter().any(|p| p == iri) {
            return false;
        }
        self.patterns.iter().any(|p| glob(p, iri))
    }
}

/// Graphs a request may read or write: all of them, or a [`GraphRule`]'s.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Graphs {
    All,
    Only(GraphRule),
}

impl Graphs {
    /// Keep graph membership and require support for materialized inferences.
    pub fn supported(self) -> Self {
        let mut rule = match self {
            Graphs::All => GraphRule {
                default_graph: true,
                blank_nodes: true,
                patterns: vec!["*".into()],
                ..Default::default()
            },
            Graphs::Only(rule) => rule,
        };
        rule.supported_inferences = true;
        Graphs::Only(rule)
    }

    /// Materialized inferences require a visible proof in this read policy.
    pub fn requires_support(&self) -> bool {
        matches!(self, Graphs::Only(r) if r.supported_inferences)
    }

    /// No graph at all.
    pub fn none() -> Graphs {
        Graphs::Only(GraphRule::default())
    }

    pub fn is_all(&self) -> bool {
        matches!(self, Graphs::All)
    }

    /// The union of two sets.
    pub fn union(&self, other: &Graphs) -> Graphs {
        match (self, other) {
            (Graphs::All, _) | (_, Graphs::All) => Graphs::All,
            (Graphs::Only(a), Graphs::Only(b)) => {
                let mut r = a.clone();
                r.extend(b);
                Graphs::Only(r)
            }
        }
    }

    /// Whether the default graph is in the set.
    pub fn default_graph(&self) -> bool {
        match self {
            Graphs::All => true,
            Graphs::Only(r) => r.default_graph,
        }
    }

    /// Whether the graph named by `term` (the default graph when `None`) is in the set.
    pub fn allows(&self, term: Option<&Term>) -> bool {
        match (self, term) {
            (Graphs::All, _) => true,
            (Graphs::Only(r), None) => r.default_graph,
            (Graphs::Only(r), Some(Term::NamedNode(n))) => {
                if n.as_str() == DEFAULT_GRAPH_IRI {
                    r.default_graph
                } else {
                    n.as_str() != UNION_GRAPH_IRI && r.matches_iri(n.as_str())
                }
            }
            (Graphs::Only(r), Some(Term::BlankNode(_))) => r.blank_nodes,
            (Graphs::Only(_), Some(_)) => false,
        }
    }

    /// Whether the graph named by `term` may be in the set once its undecided guards are
    /// decided: `false` only when the set leaves it out whatever those guards decide.
    pub fn may_allow(&self, term: Option<&Term>) -> bool {
        match (self, term) {
            (Graphs::Only(r), Some(Term::NamedNode(n)))
                if n.as_str() != DEFAULT_GRAPH_IRI && n.as_str() != UNION_GRAPH_IRI =>
            {
                r.matches_iri_with(n.as_str(), true)
            }
            _ => self.allows(term),
        }
    }

    /// The set without the named graph `iri`, which only an exact name may bring back.
    pub fn without_iri(&self, iri: &str) -> Graphs {
        let mut r = match self {
            Graphs::All => GraphRule {
                default_graph: true,
                patterns: vec!["*".into()],
                blank_nodes: true,
                ..Default::default()
            },
            Graphs::Only(r) => r.clone(),
        };
        r.iris.retain(|x| x != iri);
        r.protected.push(iri.to_string());
        r.normalize();
        Graphs::Only(r)
    }

    /// The set without the named graphs that `pattern` (an IRI, or an IRI pattern with
    /// `*`) matches, even where the set names them exactly.
    pub fn without_pattern(&self, pattern: &str) -> Graphs {
        let mut r = match self {
            Graphs::All => GraphRule {
                default_graph: true,
                patterns: vec!["*".into()],
                blank_nodes: true,
                ..Default::default()
            },
            Graphs::Only(r) => r.clone(),
        };
        r.excluded.push(pattern.to_string());
        r.normalize();
        Graphs::Only(r)
    }

    /// The set without the named graphs that `pattern` matches, except the IRIs in
    /// `exempt`, which stay in the set when it otherwise holds them. Unlike
    /// [`without_pattern`](Self::without_pattern), an exempt graph is not removed.
    pub fn guarded(&self, pattern: &str, exempt: &[String]) -> Graphs {
        let mut r = match self {
            Graphs::All => GraphRule {
                default_graph: true,
                patterns: vec!["*".into()],
                blank_nodes: true,
                ..Default::default()
            },
            Graphs::Only(r) => r.clone(),
        };
        r.guards.push(GraphGuard {
            pattern: pattern.to_string(),
            exempt: exempt.to_vec(),
            decide: None,
            bound_to: None,
        });
        r.normalize();
        Graphs::Only(r)
    }

    /// The set without the named graphs that `pattern` matches until the guard is bound
    /// to a snapshot (see [`GraphAccess::bound`]), when `decide` names the exempt ones.
    pub fn guarded_by(&self, pattern: &str, decide: Decider) -> Graphs {
        let mut r = match self {
            Graphs::All => GraphRule {
                default_graph: true,
                patterns: vec!["*".into()],
                blank_nodes: true,
                ..Default::default()
            },
            Graphs::Only(r) => r.clone(),
        };
        r.guards.push(GraphGuard {
            pattern: pattern.to_string(),
            exempt: Vec::new(),
            decide: Some(decide),
            bound_to: None,
        });
        r.normalize();
        Graphs::Only(r)
    }

    /// Whether the set has a guard, decided or not.
    pub(crate) fn has_guards(&self) -> bool {
        matches!(self, Graphs::Only(r) if !r.guards.is_empty())
    }

    /// Whether some guard of the set is undecided.
    pub fn undecided(&self) -> bool {
        matches!(self, Graphs::Only(r) if r.guards.iter().any(|g| g.decide.is_some()))
    }

    /// The set with every undecided guard decided against `snap`.
    fn bound(&self, snap: &Arc<Snapshot>, bound: BoundSnapshot) -> Graphs {
        let Graphs::Only(r) = self else {
            return Graphs::All;
        };
        let mut r = r.clone();
        for g in &mut r.guards {
            if let Some(d) = g.decide.take() {
                g.exempt = d.0.exempt(snap);
                g.bound_to = Some(bound);
            }
        }
        r.normalize();
        Graphs::Only(r)
    }

    /// Refuse any guard in this graph set that was bound against a different snapshot.
    fn check_binding(&self, snap: &Snapshot, source: Option<BoundSnapshot>) -> Result<()> {
        if let Graphs::Only(rule) = self {
            for guard in &rule.guards {
                if let Some(bound) = guard.bound_to
                    && !bound.matches(snap)
                    && Some(bound) != source
                {
                    return Err(Error::invalid(
                        "access policy was bound to a different snapshot; bind the original policy against the target snapshot",
                    ));
                }
            }
        }
        Ok(())
    }

    /// Whether the graph named by `iri` is in the set (`urn:x-arq:DefaultGraph` is the
    /// default graph).
    pub fn allows_iri(&self, iri: &str) -> bool {
        match self {
            Graphs::All => true,
            Graphs::Only(r) if iri == DEFAULT_GRAPH_IRI || iri == "default" => r.default_graph,
            Graphs::Only(r) => iri != UNION_GRAPH_IRI && r.matches_iri(iri),
        }
    }

    /// Whether the named graph IRI `iri` is in the set (`urn:x-arq:DefaultGraph` is the
    /// default graph; unlike [`allows_iri`](Self::allows_iri), literal `"default"` is
    /// treated as a named IRI rather than the default graph, matching
    /// [`allows`](Self::allows)).
    pub fn allows_named_iri(&self, iri: &str) -> bool {
        match self {
            Graphs::All => true,
            Graphs::Only(r) if iri == DEFAULT_GRAPH_IRI => r.default_graph,
            Graphs::Only(r) => iri != UNION_GRAPH_IRI && r.matches_iri(iri),
        }
    }
}

/// What one request may read and write. Writes need both: a graph is writable when it
/// is in [`write`](Self::write) and in [`read`](Self::read).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct GraphAccess {
    pub read: Graphs,
    pub write: Graphs,
    /// protections that hide some triples of the graphs read or written (`None`: none)
    pub triples: Option<Arc<TripleRules>>,
    /// the incremental views that grants name explicitly (`view:{name}`), which the
    /// caller reads whatever their inputs (spec F13 §6.1). It changes no read of the
    /// store.
    pub views: ViewGrants,
}

/// The views a caller is granted by name, an explicit declassification of each (spec
/// F13 §6.1), with the identity that audit records of their reads name.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct ViewGrants {
    /// view names (sorted, without duplicates)
    names: Arc<[String]>,
    /// the caller as audit records name it, such as a user or a token id (never a
    /// credential)
    audit_id: Option<Arc<str>>,
}

impl ViewGrants {
    /// The views `names`, granted to the caller that `audit_id` names in audit records.
    pub fn new(names: impl IntoIterator<Item = String>, audit_id: Option<&str>) -> ViewGrants {
        let mut names: Vec<String> = names.into_iter().collect();
        names.sort_unstable();
        names.dedup();
        ViewGrants {
            names: names.into(),
            audit_id: audit_id.map(Arc::from),
        }
    }

    /// Whether view `name` is granted by name.
    pub fn grants(&self, name: &str) -> bool {
        self.names
            .binary_search_by(|n| n.as_str().cmp(name))
            .is_ok()
    }

    /// The views granted by name.
    pub fn names(&self) -> &[String] {
        &self.names
    }

    /// The caller as audit records name it.
    pub fn audit_id(&self) -> Option<&str> {
        self.audit_id.as_deref()
    }
}

impl GraphAccess {
    /// Every graph, for reading and writing.
    pub fn all() -> GraphAccess {
        GraphAccess {
            read: Graphs::All,
            write: Graphs::All,
            triples: None,
            views: Default::default(),
        }
    }

    /// Graphs only, without protections of triples.
    pub fn graphs(read: Graphs, write: Graphs) -> GraphAccess {
        GraphAccess {
            read,
            write,
            triples: None,
            views: Default::default(),
        }
    }

    /// A view with protections of triples. Rules the caller's grants lift in every
    /// graph are left out, and while a rule that hides materialized inferences is in
    /// force for reads, the read graphs leave out the graph of inferences.
    pub fn with_triples(read: Graphs, write: Graphs, rules: TripleRules) -> GraphAccess {
        let rules = rules.in_force();
        let read = if rules.hides_inferences() {
            read.without_iri(triples::INFERRED_GRAPH)
        } else if rules.rules.iter().any(|r| {
            !r.read.is_all()
                && r.protection
                    .graphs
                    .as_ref()
                    .is_some_and(Graphs::requires_support)
        }) {
            read.supported()
        } else {
            read
        };
        GraphAccess {
            read,
            write,
            triples: (!rules.rules.is_empty()).then(|| Arc::new(rules)),
            views: Default::default(),
        }
    }

    /// This view with its undecided guards decided against `snap`, the snapshot the
    /// request reads (spec C22 §6.3). A view without undecided guards is returned as it
    /// is.
    ///
    /// A policy bound against `snap` is valid only for that snapshot's commit and
    /// dataset; checked read paths refuse applying it to a different commit or
    /// uncommitted view. Prefer [`crate::store::Store::prepare_read`] or
    /// [`Self::masked_controlled`] for budgeted read paths.
    pub fn bound(self: &Arc<Self>, snap: &Arc<Snapshot>) -> Arc<GraphAccess> {
        if !self.read.undecided() && !self.write.undecided() {
            return self.clone();
        }
        let bound = BoundSnapshot::of(snap);
        Arc::new(GraphAccess {
            read: self.read.bound(snap, bound),
            write: self.write.bound(snap, bound),
            triples: self.triples.clone(),
            views: self.views.clone(),
        })
    }

    /// Refuse applying a policy whose top-level or nested guards were bound against a
    /// different snapshot.
    pub fn validate_bound_snapshot(&self, snap: &Snapshot) -> Result<()> {
        self.check_bound_snapshot(snap)
    }

    /// Whether the view has a guard anywhere, in its graphs or in the graph rules of its
    /// protections of triples, whose exemptions can differ between snapshots.
    pub(crate) fn has_guards(&self) -> bool {
        self.read.has_guards()
            || self.write.has_guards()
            || self.triples.as_ref().is_some_and(|rules| {
                rules.rules.iter().any(|rule| {
                    rule.read.has_guards()
                        || rule.write.has_guards()
                        || rule
                            .protection
                            .graphs
                            .as_ref()
                            .is_some_and(Graphs::has_guards)
                })
            })
    }

    /// Refuse applying a policy whose guards were bound against a different snapshot,
    /// including nested graph rules inside triple protections.
    pub(crate) fn check_bound_snapshot(&self, snap: &Snapshot) -> Result<()> {
        self.check_binding(snap, None)
    }

    fn check_binding(&self, snap: &Snapshot, source: Option<BoundSnapshot>) -> Result<()> {
        self.read.check_binding(snap, source)?;
        self.write.check_binding(snap, source)?;
        if let Some(rules) = &self.triples {
            for rule in &rules.rules {
                rule.read.check_binding(snap, source)?;
                rule.write.check_binding(snap, source)?;
                if let Some(graphs) = &rule.protection.graphs {
                    graphs.check_binding(snap, source)?;
                }
            }
        }
        Ok(())
    }

    /// This view with every undecided guard keeping all its graphs out, for readers
    /// that cannot decide a guard at each snapshot, such as incremental views. A view
    /// without undecided guards is returned as it is.
    pub fn settled(self: &Arc<Self>) -> Arc<GraphAccess> {
        if !self.read.undecided() && !self.write.undecided() {
            return self.clone();
        }
        let settle = |g: &Graphs| match g {
            Graphs::Only(r) => {
                let mut r = r.clone();
                for g in &mut r.guards {
                    if g.decide.take().is_some() {
                        g.exempt.clear();
                    }
                }
                r.normalize();
                Graphs::Only(r)
            }
            Graphs::All => Graphs::All,
        };
        Arc::new(GraphAccess {
            read: settle(&self.read),
            write: settle(&self.write),
            triples: self.triples.clone(),
            views: self.views.clone(),
        })
    }

    /// This view with every guard keeping all its graphs out, decided or not, and bound
    /// to no snapshot. The guards of its graph sets and those of its protections' lifts
    /// are closed, so it reads no more than this view at any snapshot and is the same at
    /// every snapshot, and decisions about it can be kept across commits. The graphs a
    /// protection applies in are left as they are, since closing a guard there would
    /// make the protection hide less. Closing loses whether a guard is decided at the
    /// snapshot a request reads, which [`binds_guards`](Self::binds_guards) keeps.
    pub fn guards_closed(self: &Arc<Self>) -> Arc<GraphAccess> {
        let has = |g: &Graphs| matches!(g, Graphs::Only(r) if !r.guards.is_empty());
        let nested = self
            .triples
            .as_ref()
            .is_some_and(|t| t.rules.iter().any(|r| has(&r.read) || has(&r.write)));
        if !has(&self.read) && !has(&self.write) && !nested {
            return self.clone();
        }
        let close = |g: &Graphs| match g {
            Graphs::Only(r) if !r.guards.is_empty() => {
                let mut r = r.clone();
                for g in &mut r.guards {
                    g.decide = None;
                    g.exempt.clear();
                    g.bound_to = None;
                }
                r.normalize();
                Graphs::Only(r)
            }
            g => g.clone(),
        };
        let triples = match &self.triples {
            Some(t) if nested => Some(Arc::new(TripleRules {
                rules: t
                    .rules
                    .iter()
                    .map(|r| Rule {
                        protection: r.protection.clone(),
                        read: close(&r.read),
                        write: close(&r.write),
                    })
                    .collect(),
                caller: t.caller.clone(),
                limits: t.limits,
            })),
            t => t.clone(),
        };
        Arc::new(GraphAccess {
            read: close(&self.read),
            write: close(&self.write),
            triples,
            views: self.views.clone(),
        })
    }

    /// Whether a guard of this view's reads is decided at the snapshot a request reads,
    /// or was bound to one, rather than fixed by its grants. Reads under such a guard
    /// refuse some evidence that a view with the same guard fixed would accept (support
    /// that a stored fact of an earlier commit proves while a pattern protection is in
    /// force), so containment ([`read_contains`](Self::read_contains)) takes it into
    /// account after [`guards_closed`](Self::guards_closed) or
    /// [`settled`](Self::settled) has removed it.
    pub fn binds_guards(&self) -> bool {
        let binds = |g: &Graphs| {
            matches!(g, Graphs::Only(r)
                if r.guards.iter().any(|g| g.decide.is_some() || g.bound_to.is_some()))
        };
        binds(&self.read)
            || self
                .triples
                .as_ref()
                .is_some_and(|t| t.rules.iter().any(|r| binds(&r.read)))
    }

    /// Whether every quad that `other` reads, this view reads as well, judged from the
    /// grant sets alone (spec F13 §6.1). Both views are compared
    /// [`settled`](Self::settled), so an undecided guard exempts nothing, while a decided
    /// guard keeps its exemptions. Use [`guards_closed`](Self::guards_closed) first to
    /// ignore those too. The answer is `Ok` only when the rules prove the containment,
    /// and otherwise names the first [`Gap`] found: an inclusion that the comparison
    /// cannot prove counts as a gap.
    pub fn read_contains(
        self: &Arc<Self>,
        other: &Arc<GraphAccess>,
    ) -> std::result::Result<(), Gap> {
        self.read_contains_binding(other, self.binds_guards())
    }

    /// [`read_contains`](Self::read_contains) for a view whose guards were closed,
    /// with `binds` telling whether the view they were closed from
    /// [`binds_guards`](Self::binds_guards).
    #[doc(hidden)]
    pub fn read_contains_binding(
        self: &Arc<Self>,
        other: &Arc<GraphAccess>,
        binds: bool,
    ) -> std::result::Result<(), Gap> {
        contain::read_contains(&self.settled(), &other.settled(), binds)
    }

    /// Whether some protection hides triples from reads.
    pub fn hides_triples(&self) -> bool {
        self.read.requires_support() || self.triples.as_ref().is_some_and(|t| t.hides())
    }

    /// Whether reads see everything: every graph, and every triple of them.
    pub fn reads_everything(&self) -> bool {
        self.read.is_all() && !self.hides_triples()
    }

    /// Whether reads see every graph (no filtering is needed).
    pub fn reads_all(&self) -> bool {
        self.read.is_all()
    }

    /// Whether the graph named by `term` (the default graph when `None`) is readable.
    pub fn readable(&self, term: Option<&Term>) -> bool {
        self.read.allows(term)
    }

    /// Whether the graph named by `term` may be readable once the view's undecided
    /// guards are bound to a snapshot: `false` only when the grants refuse it whatever
    /// a guard decides. A reader that must not disclose what a snapshot holds refuses
    /// such a graph before preparing the snapshot.
    pub fn may_read(&self, term: Option<&Term>) -> bool {
        self.read.may_allow(term)
    }

    /// Whether the graph named by `term` (the default graph when `None`) is writable.
    pub fn writable(&self, term: Option<&Term>) -> bool {
        self.write.allows(term) && self.read.allows(term)
    }

    /// Whether the graph named by `iri` is writable (see [`Graphs::allows_iri`]).
    pub fn writable_iri(&self, iri: &str) -> bool {
        self.write.allows_iri(iri) && self.read.allows_iri(iri)
    }

    /// Whether the guarded named graph `iri` is readable: either reads see every graph
    /// and triple ([`Self::reads_everything`]), or `self.read` allows `iri` and at least
    /// one snapshot-bound [`GraphGuard`] whose pattern matches `iri` exempts it.
    pub fn allows_guarded_read_iri(&self, iri: &str) -> bool {
        if self.reads_everything() {
            return true;
        }
        if iri == DEFAULT_GRAPH_IRI || iri == UNION_GRAPH_IRI {
            return false;
        }
        let Graphs::Only(rule) = &self.read else {
            return false;
        };
        rule.matches_iri(iri)
            && rule.guards.iter().any(|g| {
                g.bound_to.is_some()
                    && g.decide.is_none()
                    && glob(&g.pattern, iri)
                    && g.exempt.binary_search_by(|x| x.as_str().cmp(iri)).is_ok()
            })
    }

    /// For a restricted policy (`!self.reads_everything()`), visits every graph IRI
    /// admitted by [`Self::allows_guarded_read_iri`] (may visit an IRI more than once
    /// if multiple guards exempt it) and returns `Ok(true)`. Returns `Ok(false)` when
    /// reads are unrestricted (`self.reads_everything()`), meaning any named graph is
    /// readable.
    pub fn visit_guarded_read_iris<E>(
        &self,
        mut visit: impl FnMut(&str) -> std::result::Result<(), E>,
    ) -> std::result::Result<bool, E> {
        if self.reads_everything() {
            return Ok(false);
        }
        let Graphs::Only(rule) = &self.read else {
            return Ok(true);
        };
        for g in &rule.guards {
            if g.bound_to.is_none() || g.decide.is_some() {
                continue;
            }
            for iri in &g.exempt {
                let s = iri.as_str();
                if s != DEFAULT_GRAPH_IRI
                    && s != UNION_GRAPH_IRI
                    && glob(&g.pattern, s)
                    && rule.matches_iri(s)
                {
                    visit(s)?;
                }
            }
        }
        Ok(true)
    }

    /// A stable key of the read rule (for caches).
    pub fn read_key(&self) -> String {
        format!("{:?}", self.read)
    }

    /// The key of everything that a caller's reads depend on: its graphs, and the
    /// protections of triples it keeps (C12 and C12b). Two callers with the same graphs
    /// but different lifted protections read different data, so both parts are in the key.
    pub fn view_key(&self) -> String {
        match self.triples.as_ref().filter(|t| t.hides()) {
            Some(t) => format!("{}\u{1f}{}", self.read_key(), t.read_key()),
            None => self.read_key(),
        }
    }

    /// Legacy unbudgeted helper returning `snap` with the quads its protections hide
    /// taken out (see [`triples`]), or `snap` itself when nothing is hidden. Deduplicates
    /// concurrent live callers on `snap` without retaining the masked snapshot after its
    /// last caller drops.
    ///
    /// Prefer [`crate::store::Store::prepare_read`] or [`Self::masked_controlled`] for
    /// budgeted read paths so mask storage stays bound to a [`Preparation`].
    pub fn masked(&self, snap: &Arc<Snapshot>) -> Result<Arc<Snapshot>> {
        if snap.derived.is_some() && !self.reads_everything() {
            return self.masked(&snap.asserted());
        }
        if snap.mask.is_some() && !self.read.requires_support() {
            return Ok(snap.clone());
        }
        let rules = self.triples.as_ref().filter(|t| t.hides());
        if rules.is_some()
            || self.read.requires_support()
            || (!self.reads_everything() && snap.has_evidence_projection_or_unavailable())
        {
            triples::masked(self, rules.map(Arc::as_ref), snap)
        } else {
            Ok(snap.clone())
        }
    }

    /// Prepare this policy and its mask under one request's controls and cap.
    /// Use both the returned policy and its physical snapshot. Graph restrictions
    /// remain in the policy and are not enforced by the snapshot alone.
    /// Graph, predicate and class rules use the same allowance as controlled guard
    /// providers. A protection's pattern runs as a query over the unmasked snapshot
    /// under the same preparation, its controls and its allowance.
    /// Keep the returned owner while using its borrowed view. This cap covers view
    /// preparation; query execution requires its own limits.
    pub fn masked_controlled(
        &self,
        snap: &Arc<Snapshot>,
        preparation: &Preparation,
    ) -> Result<PreparedView> {
        Input::Legacy {
            original: self,
            snap,
            binding: Binding::ReadWrite,
        }
        .prepare(preparation)
    }

    /// Like [`Self::masked_controlled`], but prepares a read-only view without
    /// binding `self.write` guards or invoking write guard providers. The returned
    /// view preserves read grants, read guards and triple protections with
    /// `write: Graphs::none()`.
    pub fn masked_controlled_read_only(
        &self,
        snap: &Arc<Snapshot>,
        preparation: &Preparation,
    ) -> Result<PreparedView> {
        Input::Legacy {
            original: self,
            snap,
            binding: Binding::ReadOnly,
        }
        .prepare(preparation)
    }

    /// Keep the rebuilt mask and its charge together without installing a raw
    /// snapshot alias in the legacy cache.
    pub(crate) fn prepare_view_rebuild(
        &self,
        snap: &Arc<Snapshot>,
        preparation: &Preparation,
    ) -> Result<PreparedView> {
        Input::Rebuild {
            original: self,
            snap,
        }
        .prepare(preparation)
    }

    /// The error of a write outside the write graphs.
    pub fn refused(term: Option<&Term>) -> Error {
        Error::NotPermitted(match term {
            None => "write access to the default graph required".to_string(),
            Some(Term::NamedNode(n)) if n.as_str() == DEFAULT_GRAPH_IRI => {
                "write access to the default graph required".to_string()
            }
            Some(t) => format!("write access to graph {t} required"),
        })
    }

    /// [`refused`](Self::refused) for a graph IRI.
    pub fn refused_iri(iri: &str) -> Error {
        if iri == DEFAULT_GRAPH_IRI || iri == "default" {
            Self::refused(None)
        } else {
            Error::NotPermitted(format!("write access to graph <{iri}> required"))
        }
    }

    /// Check that the graph `g` of `snap` is writable: [`Error::NotPermitted`] if not.
    pub fn check_write(&self, snap: &Snapshot, g: Id) -> Result<()> {
        if self.write.is_all() && self.read.is_all() {
            return Ok(());
        }
        if g == Id::DEFAULT_GRAPH {
            return if self.writable(None) {
                Ok(())
            } else {
                Err(Self::refused(None))
            };
        }
        match graph_term(snap, g) {
            Some(t) if self.writable(Some(&t)) => Ok(()),
            Some(t) => Err(Self::refused(Some(&t))),
            None => Err(Error::NotPermitted(
                "write access to an unnamed graph required".into(),
            )),
        }
    }

    /// The named graphs of `snap` that are readable, sorted by id. Kept with the
    /// snapshot per rule, so repeated queries at one commit list them once.
    pub fn visible_named(&self, snap: &Snapshot) -> Result<Arc<Vec<Id>>> {
        Ok(self.visible_named_all(snap)?.0)
    }

    /// [`visible_named`](Self::visible_named), and whether those are all the named graphs
    /// of `snap`.
    pub fn visible_named_all(&self, snap: &Snapshot) -> Result<(Arc<Vec<Id>>, bool)> {
        let key = self.read_key();
        if let Some(v) = snap.counts.view(&key) {
            return Ok(v);
        }
        let all = snap.graph_ids()?;
        let n = all.len();
        let mut v: Vec<Id> = all
            .into_iter()
            .filter(|&g| self.readable_id(snap, g))
            .collect();
        v.sort_unstable();
        let v = (Arc::new(v), false);
        let v = (v.0.clone(), v.0.len() == n);
        snap.counts.put_view(key, &v);
        Ok(v)
    }

    /// The quads of `snap` in the graphs this view reads (from the index counts of each
    /// graph).
    pub fn visible_quads(&self, snap: &Snapshot) -> Result<u64> {
        if self.read.is_all() {
            return Ok(snap.len());
        }
        let mut n = 0;
        if self.read.default_graph() {
            n += snap.count(crate::index::Perm::Gspo, &[Id::DEFAULT_GRAPH.0])?;
        }
        for g in self.visible_named(snap)?.iter() {
            n += snap.count(crate::index::Perm::Gspo, &[g.0])?;
        }
        Ok(n)
    }

    /// Whether the graph id `g` of `snap` is readable.
    pub fn readable_id(&self, snap: &Snapshot, g: Id) -> bool {
        if self.read.is_all() {
            return true;
        }
        if g == Id::DEFAULT_GRAPH {
            return self.read.default_graph();
        }
        graph_term(snap, g).is_some_and(|t| self.read.allows(Some(&t)))
    }

    /// Whether the graph id `g` of `snap` is readable, borrowing stored IRI keys instead
    /// of allocating an owned `Term`, admitting base-vocabulary reconstruction scratch
    /// via `grow` / `settled`, and polling `check`.
    pub fn readable_id_controlled<E: From<Error>>(
        &self,
        snap: &Snapshot,
        g: Id,
        mut grow: impl FnMut(usize, usize) -> std::result::Result<(), E>,
        mut settled: impl FnMut(usize) -> std::result::Result<(), E>,
        mut check: impl FnMut() -> std::result::Result<(), E>,
    ) -> std::result::Result<bool, E> {
        check()?;
        let Graphs::Only(rule) = &self.read else {
            return Ok(true);
        };
        if g == Id::DEFAULT_GRAPH {
            return Ok(rule.default_graph);
        }
        match g.tag() {
            Tag::BNode => Ok(rule.blank_nodes),
            Tag::Delta => Ok(snap.generation.dvocab.with(|v| {
                let Some(key) = v.get(g.payload()) else {
                    return false;
                };
                key.strip_prefix(b"<")
                    .and_then(|bytes| std::str::from_utf8(bytes).ok())
                    .is_some_and(|iri| self.read.allows_named_iri(iri))
            })),
            Tag::Vocab => {
                if !snap.generation.vocab.is_iri(g) {
                    return Ok(false);
                }
                let allowed = snap.generation.vocab.get_with_controlled_capacity_checked(
                    snap.generation.vocab.rank_or_end(g),
                    &mut grow,
                    &mut settled,
                    |_| check(),
                    |key| {
                        Ok(key
                            .strip_prefix(b"<")
                            .and_then(|bytes| std::str::from_utf8(bytes).ok())
                            .is_some_and(|iri| self.read.allows_named_iri(iri)))
                    },
                )?;
                Ok(allowed.unwrap_or(false))
            }
            _ => Ok(false),
        }
    }
}

/// The term naming graph `g` other than the default graph (`None` for ids that name no
/// term).
#[doc(hidden)]
pub fn graph_term(snap: &Snapshot, g: Id) -> Option<Term> {
    match g.tag() {
        Tag::BNode => Some(Term::BlankNode(crate::store::bnode_for(g))),
        Tag::Undef | Tag::Special => None,
        _ => snap.term(g),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oxrdf::NamedNode;

    #[test]
    fn globs() {
        assert!(glob("*", "anything"));
        assert!(glob("http://ex/a/*", "http://ex/a/1"));
        assert!(!glob("http://ex/a/*", "http://ex/b/1"));
        assert!(glob("http://ex/*/x", "http://ex/a/b/x"));
    }

    /// An undecided guard admits nothing until the view is bound to a snapshot.
    #[test]
    fn undecided_guards_wait_for_a_snapshot() {
        struct Fixed;
        impl GuardDecision for Fixed {
            fn exempt(&self, snap: &Arc<Snapshot>) -> Vec<String> {
                assert_eq!(snap.commit, 0);
                vec!["urn:x-guarded:a".into()]
            }
        }
        let d = Decider(Arc::new(Fixed));
        let v = Arc::new(GraphAccess::graphs(
            Graphs::All.guarded_by("urn:x-guarded:*", d.clone()),
            Graphs::none(),
        ));
        assert!(!v.read.allows_iri("urn:x-guarded:a"));
        assert!(v.read.allows_iri("urn:other"));
        let store = crate::store::Store::in_memory(crate::store::StoreOptions::default());
        let b = v.bound(&store.snapshot());
        assert!(b.read.allows_iri("urn:x-guarded:a"));
        assert!(!b.read.allows_iri("urn:x-guarded:b"));
        assert!(!b.read.undecided());
        // binding a bound view keeps it
        assert!(Arc::ptr_eq(&b, &b.bound(&store.snapshot())));
        // a union of rules keeps the undecided guard
        let u = Graphs::Only(GraphRule::new(["urn:x-guarded:a"], &[])).union(&v.read);
        assert!(!u.allows_iri("urn:x-guarded:a"));
        assert!(u.undecided());
    }

    #[test]
    fn guards_keep_out_all_but_their_exempt_graphs() {
        let g = Graphs::All.guarded("urn:x-guarded:*", &["urn:x-guarded:a".into()]);
        assert!(g.allows_iri("urn:x-guarded:a"));
        assert!(!g.allows_iri("urn:x-guarded:b"));
        assert!(g.allows_iri("http://ex/other"));
        assert!(g.default_graph());
        // an exempt graph still needs the rule to hold it
        let only = Graphs::Only(GraphRule::new(["http://ex/*"], &[]))
            .guarded("urn:x-guarded:*", &["urn:x-guarded:a".into()]);
        assert!(!only.allows_iri("urn:x-guarded:a"));
        // an exact grant does not pass a guard
        let exact =
            Graphs::Only(GraphRule::new(["urn:x-guarded:b"], &[])).guarded("urn:x-guarded:*", &[]);
        assert!(!exact.allows_iri("urn:x-guarded:b"));
        // without_pattern still removes an exempt graph
        assert!(
            !g.without_pattern("urn:x-guarded:a")
                .allows_iri("urn:x-guarded:a")
        );
        // a union keeps both sides' guards
        let u = g.union(&Graphs::All.guarded("urn:x-guarded:*", &[]));
        assert!(!u.allows_iri("urn:x-guarded:a"));
        assert!(!u.allows_iri("urn:x-guarded:b"));
        assert_eq!(
            g,
            Graphs::All.guarded("urn:x-guarded:*", &["urn:x-guarded:a".into()]),
            "normalized"
        );
    }

    #[test]
    fn rules() {
        let r = GraphRule::new(
            ["http://ex/a/*", "default", "http://ex/one"],
            &["urn:x-sparkles:inferred"],
        );
        assert!(r.default_graph);
        assert!(r.matches_iri("http://ex/a/1"));
        assert!(r.matches_iri("http://ex/one"));
        assert!(!r.matches_iri("http://ex/one/two"));
        let any = GraphRule::new(["*"], &["urn:x-sparkles:inferred"]);
        assert!(any.matches_iri("http://ex/z"));
        assert!(!any.matches_iri("urn:x-sparkles:inferred"));
        assert!(!any.default_graph);
        let exact = GraphRule::new(["urn:x-sparkles:inferred"], &["urn:x-sparkles:inferred"]);
        assert!(exact.matches_iri("urn:x-sparkles:inferred"));
        let g = Graphs::Only(r);
        let n = |s: &str| Term::NamedNode(NamedNode::new_unchecked(s));
        assert!(g.allows(None));
        assert!(g.allows(Some(&n(DEFAULT_GRAPH_IRI))));
        assert!(!g.allows(Some(&n(UNION_GRAPH_IRI))));
        assert!(!g.allows(Some(&Term::BlankNode(oxrdf::BlankNode::default()))));
        let a = GraphAccess {
            read: g.clone(),
            write: Graphs::Only(GraphRule::new(["http://ex/a/1", "http://ex/z"], &[])),
            triples: None,
            views: Default::default(),
        };
        assert!(a.writable(Some(&n("http://ex/a/1"))));
        // writable only when readable too
        assert!(!a.writable(Some(&n("http://ex/z"))));
        assert!(!a.writable(None));
        assert_eq!(Graphs::All.union(&g), Graphs::All);
        assert!(Graphs::none().union(&g).allows(None));
    }
}

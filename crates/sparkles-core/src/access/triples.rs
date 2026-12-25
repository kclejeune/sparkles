//! Triple-level access: protections that hide some triples of the graphs a view reads,
//! and keep a caller from writing them (spec C12, Phase 2).
//!
//! A [`Protection`] matches triples by predicate, by the class of their subject, and by
//! graph. A caller sees a matched triple only when one of its grants lifts the
//! protection in the triple's graph, or when the protection's pattern matches the
//! triple with the caller's attributes bound. Every protection that matches a triple
//! must be lifted, so protections combine like deny rules that override, while the
//! grants that lift them form a union. Neither depends on the order of the rules.
//!
//! Rules are never evaluated per triple during a query. For a snapshot and a view, the
//! quads the view hides are worked out once, as sets: the quads of the protected
//! predicates, the quads of the subjects of the protected classes, and the subjects (or
//! triples) a pattern lets through. The hidden quads are then applied to the snapshot
//! as extra deletions ([`masked`]). The masked snapshot is an ordinary state of the
//! store, so every scan, count, statistics correction, path, search and diff of the
//! engine reads the visible triples only, with no operator knowing about the rules.

use super::{GraphAccess, Graphs, glob, graph_term};
use crate::error::{Budget, BudgetKind, Error, Result};
use crate::id::Id;
use crate::index::{Key, Perm};
use crate::store::{Chunk, Snapshot};
use oxrdf::Term;
use rustc_hash::{FxHashMap, FxHashSet};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

pub(crate) mod controlled;
#[doc(hidden)]
pub mod evidence;
pub mod support;

pub use crate::INFERRED_GRAPH;
const RDF_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
const SUB_CLASS_OF: &str = "http://www.w3.org/2000/01/rdf-schema#subClassOf";

/// Triples that only some callers may read or write.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Protection {
    /// the name grants lift it by
    pub name: String,
    /// predicate IRIs and IRI patterns with `*` (`None`: every predicate)
    pub predicates: Option<Vec<String>>,
    /// subject classes (`None`: every subject)
    pub classes: Option<Vec<String>>,
    /// a subject of a subclass (through `rdfs:subClassOf` in any graph) counts
    pub subclasses: bool,
    /// the graphs it applies in (`None`: every graph)
    pub graphs: Option<Graphs>,
    /// a SPARQL group graph pattern: a matched triple passes when the pattern has a
    /// solution for it (its `?s` or `?this`, `?p` and `?o`, those it uses) with the
    /// caller bound to `?user`, `?role` and `?group`
    pub pattern: Option<String>,
    /// prefixes of the pattern
    pub prefixes: BTreeMap<String, String>,
    /// while it is in force for a caller, the caller does not read the graph of
    /// materialized inferences, which may restate what it hides
    pub hide_inferences: bool,
}

impl Protection {
    /// Whether the predicate `iri` is in the protection's scope.
    pub fn covers_predicate(&self, iri: &str) -> bool {
        self.predicates.as_ref().is_none_or(|ps| {
            ps.iter()
                .any(|p| p == iri || p.contains('*') && glob(p, iri))
        })
    }

    /// Whether the graph named by `g` (`None`: the default graph) is in the scope.
    pub fn covers_graph(&self, g: Option<&Term>) -> bool {
        self.graphs.as_ref().is_none_or(|gs| gs.allows(g))
    }

    /// Whether the pattern lets the same triples through every time it is evaluated on
    /// one snapshot for one caller (spec F13 §6.1). It is `true` without a pattern, and
    /// otherwise only when every construct of the pattern is on a list of those whose
    /// results depend on the snapshot and the caller alone. A call of `NOW()`, `RAND()`,
    /// `UUID()`, `STRUUID()`, `BNODE()` or an extension function, a SERVICE, a property
    /// function, a LIMIT or OFFSET, and an aggregate other than `COUNT`
    /// make it `false`, as does a pattern that does not parse.
    pub fn stable(&self) -> bool {
        let Some(pattern) = &self.pattern else {
            return true;
        };
        // every attribute bound, so that the query has the shape any caller's has
        let caller = Caller {
            user: Some("u".into()),
            roles: vec!["r".into()],
            groups: vec!["g".into()],
        };
        pattern_query(self, pattern, &caller)
            .is_some_and(|(q, _)| crate::sparql::stable::query_is_stable(&q))
    }
}

/// The attributes of a caller that patterns may use.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Caller {
    /// bound to `?user` (unbound for anonymous callers)
    pub user: Option<String>,
    /// each one is a value of `?role`
    pub roles: Vec<String>,
    /// each one is a value of `?group`
    pub groups: Vec<String>,
}

/// A protection as it applies to one caller.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Rule {
    pub protection: Arc<Protection>,
    /// the graphs where the caller's grants lift it for reading
    pub read: Graphs,
    /// the graphs where the caller's grants lift it for writing
    pub write: Graphs,
}

/// Limits on the work of applying rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Limits {
    /// the most quads a view may hide at one commit
    pub max_hidden: u64,
    /// the most solutions a protection's pattern may have
    pub max_pattern_rows: u64,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            max_hidden: 5_000_000,
            max_pattern_rows: 1_000_000,
        }
    }
}

/// The protections of one view, with the caller they apply to.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TripleRules {
    pub rules: Vec<Rule>,
    pub caller: Caller,
    pub limits: Limits,
}

impl TripleRules {
    /// The rules that some graph does not lift, for reading or for writing.
    pub fn in_force(mut self) -> TripleRules {
        self.rules.retain(|r| !r.read.is_all() || !r.write.is_all());
        self
    }

    /// Whether some rule hides triples from reads.
    pub fn hides(&self) -> bool {
        self.rules.iter().any(|r| !r.read.is_all())
    }

    /// Whether some rule limits writes.
    pub fn limits_writes(&self) -> bool {
        self.rules.iter().any(|r| !r.write.is_all())
    }

    /// Whether a rule in force for reads hides the graph of inferences.
    pub fn hides_inferences(&self) -> bool {
        self.rules
            .iter()
            .any(|r| !r.read.is_all() && r.protection.hide_inferences)
    }

    /// Whether the rules in force for reads match triples by predicate and graph
    /// only, so that whether a quad is hidden depends on the quad alone and not on the
    /// state of the store.
    pub fn state_independent(&self) -> bool {
        self.reads().all(|r| {
            r.protection.classes.is_none()
                && r.protection.pattern.is_none()
                && !r
                    .protection
                    .graphs
                    .as_ref()
                    .is_some_and(Graphs::requires_support)
        })
    }

    /// For [`state_independent`](Self::state_independent) rules: whether a quad with the
    /// predicate `pred` in the graph `g` (`None`: the default graph) is hidden.
    pub fn hides_quad(&self, pred: &str, g: Option<&Term>) -> bool {
        self.reads().any(|r| {
            r.protection.covers_predicate(pred) && r.protection.covers_graph(g) && !r.read.allows(g)
        })
    }

    /// For [`state_independent`](Self::state_independent) rules: a key of the predicates
    /// they hide in the graph `g` (`None`: the default graph), and `None` when they hide
    /// nothing there. Rules with equal keys hide the same quads of the graph, whatever
    /// they hide elsewhere.
    pub fn graph_key(&self, g: Option<&Term>) -> Option<String> {
        let mut hidden: Vec<Option<Vec<&str>>> = self
            .reads()
            .filter(|r| r.protection.covers_graph(g) && !r.read.allows(g))
            .map(|r| {
                r.protection.predicates.as_ref().map(|ps| {
                    let mut ps: Vec<&str> = ps.iter().map(String::as_str).collect();
                    ps.sort_unstable();
                    ps
                })
            })
            .collect();
        hidden.sort();
        hidden.dedup();
        (!hidden.is_empty()).then(|| format!("{hidden:?}"))
    }

    fn reads(&self) -> impl Iterator<Item = &Rule> {
        self.rules.iter().filter(|r| !r.read.is_all())
    }

    /// A key of what the rules hide from reads: equal keys hide the same quads of a
    /// snapshot. The caller is part of it only when a pattern may use it.
    pub fn read_key(&self) -> String {
        let rules: Vec<(&Protection, &Graphs)> =
            self.reads().map(|r| (&*r.protection, &r.read)).collect();
        if rules.iter().any(|(p, _)| p.pattern.is_some()) {
            format!("{rules:?}|{:?}|{:?}", self.caller, self.limits)
        } else {
            format!("{rules:?}|{:?}", self.limits)
        }
    }
}

/// Link back to the base snapshot's non-owning mask deduplication slot so dropping
/// the last masked snapshot evicts its dead entry on a best-effort basis.
pub(crate) struct MaskCacheLink {
    text: crate::text::MaskTextIdentity,
    cache: std::sync::Weak<crate::sparql::stats::CountCache>,
    kind: crate::sparql::stats::MaskCacheKind,
    slot: crate::sparql::stats::MaskSlot,
}

/// The quads a view hides at one commit: what a masked snapshot leaves out.
///
/// External callers cannot forge a masked snapshot directly:
///
/// ```compile_fail
/// use sparkles_core::access::triples;
/// use sparkles_core::store::Snapshot;
/// fn forge(snap: &Snapshot) -> Snapshot {
///     triples::apply(snap, Vec::new(), String::new())
/// }
/// ```
pub struct Mask {
    /// The exact physical input against which core decided guards before masking.
    pub(crate) source: Option<crate::access::BoundSnapshot>,
    /// unique in the process (caches keyed by a snapshot's identity tell masks apart)
    pub id: u64,
    /// the view's key: two masks of one commit with the same key hide the same quads
    pub key: String,
    /// the hidden quads as SPO keys, sorted
    pub hidden: Vec<Key>,
    /// the bytes of delta nodes the masked snapshot alone owns: those that hiding the
    /// quads copied or created
    pub(crate) retained: u64,
    /// Original GSPO roots for text overlays. The mask's deletions are not RDF changes.
    #[cfg(feature = "text")]
    pub(crate) text_delta: Option<[crate::store::KeySet; 2]>,
    /// optional non-owning link to evict our dead slot from the base snapshot's cache
    pub(crate) cache_link: std::sync::OnceLock<MaskCacheLink>,
    pub(crate) session_hold: Option<Arc<super::Reservation>>,
}

impl std::fmt::Debug for Mask {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Mask")
            .field("id", &self.id)
            .field("key", &self.key)
            .field("hidden", &self.hidden)
            .field("retained", &self.retained)
            .finish()
    }
}

impl Drop for Mask {
    fn drop(&mut self) {
        if let Some(link) = self.cache_link.get()
            && let Some(cache) = link.cache.upgrade()
        {
            cache.evict_mask_slot(link.kind, &self.key, link.text, &link.slot);
        }
    }
}

impl Mask {
    #[cfg(feature = "text")]
    fn text_delta(snap: &Snapshot) -> Option<[crate::store::KeySet; 2]> {
        snap.text.as_ref()?.overlay_base.as_ref()?;
        Some(
            snap.mask
                .as_ref()
                .and_then(|mask| mask.text_delta.clone())
                .unwrap_or_else(|| snap.delta.change_keys().map(Clone::clone)),
        )
    }

    /// Whether the quad `[s, p, o, g]` is hidden.
    pub fn hides(&self, q: &[u64; 4]) -> bool {
        self.hidden.binary_search(q).is_ok()
    }

    pub(crate) fn attach_cache(
        &self,
        cache: &Arc<crate::sparql::stats::CountCache>,
        kind: crate::sparql::stats::MaskCacheKind,
        text: crate::text::MaskTextIdentity,
        slot: crate::sparql::stats::MaskSlot,
    ) {
        let _ = self.cache_link.set(MaskCacheLink {
            cache: Arc::downgrade(cache),
            kind,
            text,
            slot,
        });
    }
}

static MASK_IDS: AtomicU64 = AtomicU64::new(1);

/// `snap` with the quads the view hides taken out, deduplicated on `snap` while live
/// without retaining the masked snapshot after its last caller drops.
pub(super) fn masked(
    access: &GraphAccess,
    rules: Option<&TripleRules>,
    snap: &Arc<Snapshot>,
) -> Result<Arc<Snapshot>> {
    let ev_config = if access.reads_everything() {
        evidence::EvidenceConfig::None
    } else {
        snap.evidence_projection_config()
    };
    let ev_cfg = match &ev_config {
        evidence::EvidenceConfig::None => None,
        evidence::EvidenceConfig::Active(cfg) => Some(cfg),
        evidence::EvidenceConfig::Unavailable(reason) => {
            return Err(evidence::unavailable_error(reason));
        }
    };
    let ev_policy_applicable =
        ev_cfg.is_some_and(|cfg| cfg.has_readable_policy_output_uncontrolled(access));
    let ev_active = match ev_cfg {
        Some(cfg) if ev_policy_applicable => {
            cfg.has_applicable_output_uncontrolled(access, snap)?
        }
        _ => false,
    };
    if rules.is_none() && !ev_active && !access.read.requires_support() {
        return Ok(snap.clone());
    }
    let mut key = match rules {
        Some(rules) => format!("{:?}|{}", access.read, rules.read_key()),
        None => format!("{:?}|none", access.read),
    };
    if ev_policy_applicable && let Some(cfg) = ev_cfg {
        key.push_str("|ev:");
        key.push_str(&cfg.fingerprint);
    }
    let generation = support::generation(access, snap);
    if let Some(id) = generation {
        key.push_str(&format!("|proof:{id}"));
    }
    if let Some(mask) = &snap.mask {
        if mask.key != key {
            return Err(Error::Unsupported(
                "cannot check inference support on another policy's mask".into(),
            ));
        }
        support::validate(access, snap, generation)?;
        return Ok(snap.clone());
    }
    let text = crate::text::MaskTextIdentity::of(snap);
    let slot = snap.counts.mask_slot(&key, text);
    let mut held = slot.lock();
    if let Some(m) = held.upgrade() {
        drop(held);
        support::validate(access, snap, generation)?;
        return Ok(m);
    }
    let compute = || -> Result<Vec<Key>> {
        let mut hidden = match rules {
            Some(rules) => hidden_quads(access, rules, snap)?,
            None => Vec::new(),
        };
        if ev_active && let Some(cfg) = ev_cfg {
            let limits = rules.map_or_else(Limits::default, |r| r.limits);
            let prep = crate::access::Preparation::new(
                crate::task::Control::none(),
                crate::evidence::resolve::MEMORY_BYTES,
            )?;
            let mut extra = crate::access::preparation::Buffer::new(&prep)?;
            evidence::append_hidden(access, &hidden, cfg, snap, &limits, &prep, &mut extra)?;
            if !extra.is_empty() {
                let total = hidden.len().saturating_add(extra.len()) as u64;
                if total > limits.max_hidden {
                    return Err(too_many(&limits, total));
                }
                let _merge = prep.reserve((extra.len() as u64).saturating_mul(32))?;
                hidden.extend_from_slice(&extra);
                hidden.sort_unstable();
                hidden.dedup();
            }
        }
        if access.read.requires_support() {
            let prep = crate::access::Preparation::new(
                crate::task::Control::none(),
                crate::evidence::resolve::MEMORY_BYTES,
            )?;
            let mut buffer = crate::access::preparation::Buffer::new(&prep)?;
            for key in hidden {
                buffer.push(key)?;
            }
            support::filter(access, snap, &prep, &mut buffer, generation, None)?;
            support::validate(access, snap, generation)?;
            hidden = buffer.into_parts().0;
        }
        Ok(hidden)
    };
    let hidden = match compute() {
        Ok(hidden) => hidden,
        Err(err) => {
            drop(held);
            snap.counts.evict_mask_slot(
                crate::sparql::stats::MaskCacheKind::Legacy,
                &key,
                text,
                &slot,
            );
            return Err(err);
        }
    };
    let m = Arc::new(apply(snap, hidden, key));
    *held = Arc::downgrade(&m);
    if let Some(mask) = &m.mask {
        mask.attach_cache(
            &snap.counts,
            crate::sparql::stats::MaskCacheKind::Legacy,
            text,
            slot.clone(),
        );
    }
    Ok(m)
}

/// `snap` with the quads `hidden` (SPO keys, sorted, all present in `snap`) taken out:
/// those of the base become deletions, those the delta inserted leave it, and the delta's
/// predicate statistics follow. The counts and the caches keyed by the snapshot start
/// empty.
pub(crate) fn apply(snap: &Snapshot, hidden: Vec<Key>, key: String) -> Snapshot {
    use rayon::prelude::*;
    let spo = Perm::Spo.index();
    let (from_ins, from_base): (Vec<Key>, Vec<Key>) =
        hidden.iter().partition(|k| snap.delta.ins[spo].contains(k));
    // the writes count the nodes they copy or create: what the mask alone owns
    let dels: Vec<_> = crate::store::tier::LocalOnly::parallel(|| {
        Perm::ALL
            .par_iter()
            .map(|&p| {
                let mut del = snap.delta.del[p.index()].clone();
                let mut allocated = 0u64;
                for k in &from_base {
                    del.insert_metered(p.to_key(&Perm::Spo.to_quad(k)), &mut allocated);
                }
                (del, allocated)
            })
            .collect()
    });
    let mut delta = snap.delta.clone();
    let mut retained = 0u64;
    for (i, (del, allocated)) in dels.into_iter().enumerate() {
        delta.del[i] = del;
        retained = retained.saturating_add(allocated);
    }
    let from_ins: Vec<[Id; 4]> = from_ins.iter().map(|k| Perm::Spo.to_quad(k)).collect();
    if !from_ins.is_empty() {
        retained = retained
            .saturating_add(crate::store::tier::LocalOnly::parallel(|| {
                delta.remove_inserted_all_metered(&from_ins)
            }))
            .saturating_add(delta.predicate_bytes_bound());
        if !delta.reifiers_ins.is_empty() {
            let mut reifier_allocated = 0u64;
            for q in &from_ins {
                if let Some((hs, ho)) = snap.generation.is_rdf_reifies_triple(q[1], q[2]) {
                    for h in [hs, ho].into_iter().flatten() {
                        delta
                            .reifiers_ins
                            .remove_metered(&[q[3].0, h, q[0].0, q[2].0], &mut reifier_allocated);
                    }
                }
            }
            retained = retained.saturating_add(reifier_allocated);
        }
    }
    Snapshot {
        delta,
        counts: Default::default(),
        mask: Some(Arc::new(Mask {
            source: Some(crate::access::BoundSnapshot::of(snap)),
            id: MASK_IDS.fetch_add(1, Ordering::Relaxed),
            key,
            hidden,
            retained,
            #[cfg(feature = "text")]
            text_delta: Mask::text_delta(snap),
            cache_link: std::sync::OnceLock::new(),
            session_hold: None,
        })),
        ..snap.clone()
    }
}

/// What the graphs of quads are, worked out once per graph id.
struct GraphInfo<'a> {
    snap: &'a Snapshot,
    memo: FxHashMap<u64, Option<Term>>,
}

impl<'a> GraphInfo<'a> {
    fn new(snap: &'a Snapshot) -> GraphInfo<'a> {
        GraphInfo {
            snap,
            memo: Default::default(),
        }
    }

    /// The term naming graph `g` (`None` for the default graph), `Err(())` for an id
    /// that names no term.
    fn term(&mut self, g: u64) -> std::result::Result<Option<&Term>, ()> {
        if g == Id::DEFAULT_GRAPH.0 {
            return Ok(None);
        }
        let snap = self.snap;
        self.memo
            .entry(g)
            .or_insert_with(|| graph_term(snap, Id(g)))
            .as_ref()
            .map(Some)
            .ok_or(())
    }
}

/// The solutions of a protection's pattern, as the keys a triple is looked up by.
#[derive(Debug)]
#[doc(hidden)]
pub enum Passes {
    /// the pattern uses none of `?s`, `?p` and `?o`, and has a solution
    All,
    /// the same, without a solution
    None,
    /// the `?s` (or `?this`), `?p` and `?o` values of the solutions, where `cols` says
    /// which of the three the pattern binds (the others are 0)
    Keys {
        cols: [bool; 3],
        set: FxHashSet<[u64; 3]>,
    },
}

impl Passes {
    #[doc(hidden)]
    pub fn passes(&self, q: &[u64; 4]) -> bool {
        match self {
            Passes::All => true,
            Passes::None => false,
            Passes::Keys { cols, set } => {
                let k = [
                    if cols[0] { q[0] } else { 0 },
                    if cols[1] { q[1] } else { 0 },
                    if cols[2] { q[2] } else { 0 },
                ];
                set.contains(&k)
            }
        }
    }
}

/// The variables of a pattern among `vars` (by a scan of its text: a name in a string
/// only adds a binding).
fn uses(pattern: &str, var: &str) -> bool {
    let b = pattern.as_bytes();
    let mut i = 0;
    while let Some(j) = pattern[i..].find(var) {
        let at = i + j;
        let before = at.checked_sub(1).map(|k| b[k]);
        let after = b.get(at + var.len()).copied();
        if matches!(before, Some(b'?' | b'$'))
            && !after.is_some_and(|c| c.is_ascii_alphanumeric() || c == b'_')
        {
            return true;
        }
        i = at + var.len();
    }
    false
}

/// The query that evaluates a protection's pattern for a caller, and which of `?s`,
/// `?p` and `?o` it projects (the subject's variable is `?this` when the pattern uses
/// it). `None` when the caller lacks an attribute the pattern uses (it matches nothing).
pub fn pattern_query(
    p: &Protection,
    pattern: &str,
    caller: &Caller,
) -> Option<(String, [bool; 3])> {
    let lit = |v: &str| oxrdf::Literal::new_simple_literal(v).to_string();
    let mut q = String::new();
    for (k, v) in &p.prefixes {
        q.push_str(&format!("PREFIX {k}: <{v}>\n"));
    }
    let subject = if uses(pattern, "this") { "this" } else { "s" };
    let cols = [
        uses(pattern, subject),
        uses(pattern, "p"),
        uses(pattern, "o"),
    ];
    let mut proj = String::new();
    for (on, v) in cols.iter().zip([subject, "p", "o"]) {
        if *on {
            proj.push_str(&format!(" ?{v}"));
        }
    }
    if proj.is_empty() {
        proj.push_str(" (1 AS ?any)");
    }
    q.push_str(&format!("SELECT DISTINCT{proj} WHERE {{\n"));
    let mut values = |var: &str, vals: &[String]| -> bool {
        if !uses(pattern, var) {
            return true;
        }
        if vals.is_empty() {
            return false;
        }
        let vs: Vec<String> = vals.iter().map(|v| lit(v)).collect();
        q.push_str(&format!("  VALUES ?{var} {{ {} }}\n", vs.join(" ")));
        true
    };
    let user: Vec<String> = caller.user.iter().cloned().collect();
    if !values("user", &user) || !values("role", &caller.roles) || !values("group", &caller.groups)
    {
        return None;
    }
    q.push_str(&format!("  {{ {pattern}\n  }}\n}}"));
    Some((q, cols))
}

/// Evaluate a protection's pattern on `snap` (every graph merged into the default
/// graph, `GRAPH` for the named ones), within the limits.
#[doc(hidden)]
pub fn passes(
    snap: &Arc<Snapshot>,
    p: &Protection,
    caller: &Caller,
    limits: &Limits,
) -> Result<Passes> {
    let Some(pattern) = &p.pattern else {
        return Ok(Passes::None);
    };
    let Some((q, cols)) = pattern_query(p, pattern, caller) else {
        return Ok(Passes::None);
    };
    let opts = crate::sparql::QueryOptions {
        max_rows: Some(usize::try_from(limits.max_pattern_rows).unwrap_or(usize::MAX)),
        ..Default::default()
    };
    let r = crate::sparql::query_pattern(snap.clone(), &q, &opts).map_err(|e| match e {
        Error::BudgetExceeded(_) => Error::BudgetExceeded(Budget {
            kind: BudgetKind::Rows,
            limit: limits.max_pattern_rows,
            requested: limits.max_pattern_rows.saturating_add(1),
        }),
        Error::SparqlSyntax(e) => {
            Error::invalid(format!("the pattern of protection '{}': {e}", p.name))
        }
        e => e,
    })?;
    if r.table().len() as u64 > limits.max_pattern_rows {
        return Err(Error::BudgetExceeded(Budget {
            kind: BudgetKind::Rows,
            limit: limits.max_pattern_rows,
            requested: r.table().len() as u64,
        }));
    }
    if !cols.iter().any(|c| *c) {
        return Ok(if r.table().is_empty() {
            Passes::None
        } else {
            Passes::All
        });
    }
    let mut set = FxHashSet::default();
    let n = cols.iter().filter(|c| **c).count();
    for i in 0..r.table().len() {
        let mut k = [0u64; 3];
        let mut c = 0;
        for (j, on) in cols.iter().enumerate() {
            if *on {
                k[j] = r.table().get(i, c)?.0;
                c += 1;
            }
        }
        debug_assert_eq!(c, n);
        set.insert(k);
    }
    Ok(Passes::Keys { cols, set })
}

/// The classes `classes` and, with `subclasses`, every class below them through
/// `rdfs:subClassOf` in any graph of `snap` (ids of stored terms).
pub(crate) fn class_closure(
    snap: &Snapshot,
    classes: &[String],
    subclasses: bool,
) -> Result<FxHashSet<u64>> {
    let mut out: FxHashSet<u64> = classes
        .iter()
        .filter_map(|c| snap.lookup_iri(c))
        .map(|id| id.0)
        .collect();
    if !subclasses {
        return Ok(out);
    }
    let Some(sub) = snap.lookup_iri(SUB_CLASS_OF) else {
        return Ok(out);
    };
    let mut frontier: Vec<u64> = out.iter().copied().collect();
    while let Some(c) = frontier.pop() {
        for k in snap.scan_keys(Perm::Pos, &[sub.0, c])? {
            let s = Perm::Pos.to_quad(&k)[0].0;
            if out.insert(s) {
                frontier.push(s);
            }
        }
    }
    Ok(out)
}

/// The subjects with an `rdf:type` in `closure`, in any graph of `snap`, sorted.
fn class_members(snap: &Snapshot, closure: &FxHashSet<u64>) -> Result<Vec<u64>> {
    let Some(t) = snap.lookup_iri(RDF_TYPE) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for &c in closure {
        for k in snap.scan_keys(Perm::Pos, &[t.0, c])? {
            out.push(Perm::Pos.to_quad(&k)[0].0);
        }
    }
    out.sort_unstable();
    out.dedup();
    Ok(out)
}

/// The predicate ids of `snap` in a protection's predicate scope, sorted (`None`: every
/// predicate).
fn predicate_ids(snap: &Snapshot, p: &Protection) -> Result<Option<Vec<u64>>> {
    let Some(ps) = &p.predicates else {
        return Ok(None);
    };
    let mut out: Vec<u64> = ps
        .iter()
        .filter(|x| !x.contains('*'))
        .filter_map(|x| snap.lookup_iri(x))
        .map(|id| id.0)
        .collect();
    if ps.iter().any(|x| x.contains('*')) {
        for pid in snap.distinct_first(Perm::Pso)? {
            if let Some(Term::NamedNode(n)) = snap.term(Id(pid))
                && p.covers_predicate(n.as_str())
            {
                out.push(pid);
            }
        }
    }
    out.sort_unstable();
    out.dedup();
    Ok(Some(out))
}

/// Visit the quads of `snap` whose key starts with `prefix` in `perm`, as quads.
fn each_quad(
    snap: &Snapshot,
    perm: Perm,
    prefix: &[u64],
    f: &mut dyn FnMut([u64; 4]) -> Result<()>,
) -> Result<()> {
    snap.scan(perm, prefix, |c| {
        match c {
            Chunk::Block(b, s, e) => {
                for i in s..e {
                    let q = perm.to_quad(&b.key(i));
                    f([q[0].0, q[1].0, q[2].0, q[3].0])?;
                }
            }
            Chunk::Row(k) => {
                let q = perm.to_quad(&k);
                f([q[0].0, q[1].0, q[2].0, q[3].0])?;
            }
        }
        Ok(true)
    })
}

fn too_many(limits: &Limits, n: u64) -> Error {
    Error::BudgetExceeded(Budget {
        kind: BudgetKind::HiddenQuads,
        limit: limits.max_hidden,
        requested: n,
    })
}

/// The quads of `snap` the view hides: in a graph it reads, matched by a rule in force
/// for reads that the caller's grants do not lift in that graph and whose pattern
/// does not let the triple through. SPO keys, sorted.
fn hidden_quads(
    access: &GraphAccess,
    rules: &TripleRules,
    snap: &Arc<Snapshot>,
) -> Result<Vec<Key>> {
    let mut hidden: Vec<Key> = Vec::new();
    let mut graphs = GraphInfo::new(snap);
    // whether each graph is read at all (quads of other graphs need no mask)
    let mut read: FxHashMap<u64, bool> = Default::default();
    for rule in rules.reads() {
        let p = &rule.protection;
        let preds = predicate_ids(snap, p)?;
        let members = match &p.classes {
            Some(cs) => Some(class_members(
                snap,
                &class_closure(snap, cs, p.subclasses)?,
            )?),
            None => None,
        };
        let pass = match &p.pattern {
            Some(_) => Some(passes(snap, p, &rules.caller, &rules.limits)?),
            None => None,
        };
        // (graph id → hidden by this rule in that graph, before the pattern)
        let mut by_graph: FxHashMap<u64, bool> = Default::default();
        let mut visit = |q: [u64; 4]| -> Result<()> {
            let g = q[3];
            let hide = match by_graph.get(&g) {
                Some(h) => *h,
                None => {
                    let readable = *read
                        .entry(g)
                        .or_insert_with(|| access.readable_id(snap, Id(g)));
                    let h = readable
                        && match graphs.term(g) {
                            Ok(t) => p.covers_graph(t) && !rule.read.allows(t),
                            // an id that names no graph: never in a view
                            Err(()) => false,
                        };
                    by_graph.insert(g, h);
                    h
                }
            };
            if hide && !pass.as_ref().is_some_and(|ps| ps.passes(&q)) {
                hidden.push(q);
                if hidden.len() as u64 > rules.limits.max_hidden {
                    return Err(too_many(&rules.limits, hidden.len() as u64));
                }
            }
            Ok(())
        };
        match (&members, &preds) {
            (Some(m), preds) => {
                for &s in m {
                    each_quad(snap, Perm::Spo, &[s], &mut |q| {
                        if preds
                            .as_ref()
                            .is_none_or(|ps| ps.binary_search(&q[1]).is_ok())
                        {
                            visit(q)?;
                        }
                        Ok(())
                    })?;
                }
            }
            (None, Some(ps)) => {
                for &pid in ps {
                    each_quad(snap, Perm::Pso, &[pid], &mut visit)?;
                }
            }
            (None, None) => each_quad(snap, Perm::Gspo, &[], &mut visit)?,
        }
    }
    hidden.sort_unstable();
    hidden.dedup();
    Ok(hidden)
}

/// The rules of a view applied to writes at one state of the store: the protection of
/// each quad a write asks to insert or delete. Class members and pattern solutions are
/// looked up for the quads asked about only.
pub struct WriteCheck {
    rules: Arc<TripleRules>,
    snap: Arc<Snapshot>,
    rdf_type: Option<u64>,
    sub_class_of: Option<u64>,
    /// per rule: the class closure (rules with classes)
    closures: Vec<Option<FxHashSet<u64>>>,
    /// per rule: the pattern's solutions, worked out on first use
    passes: Vec<Option<Passes>>,
    /// (rule, subject) → member of the rule's classes
    members: FxHashMap<(usize, u64), bool>,
    /// predicate id → IRI
    preds: FxHashMap<u64, Option<String>>,
    graphs: FxHashMap<u64, Option<Term>>,
}

impl WriteCheck {
    /// The check of `rules` at the state `snap` (`None` when no rule limits writes).
    pub fn new(rules: &Arc<TripleRules>, snap: Arc<Snapshot>) -> Result<Option<WriteCheck>> {
        if !rules.limits_writes() {
            return Ok(None);
        }
        let mut closures = Vec::with_capacity(rules.rules.len());
        for r in &rules.rules {
            closures.push(match &r.protection.classes {
                Some(cs) if !r.write.is_all() => {
                    Some(class_closure(&snap, cs, r.protection.subclasses)?)
                }
                _ => None,
            });
        }
        Ok(Some(WriteCheck {
            rules: rules.clone(),
            rdf_type: snap.lookup_iri(RDF_TYPE).map(|i| i.0),
            sub_class_of: snap.lookup_iri(SUB_CLASS_OF).map(|i| i.0),
            passes: (0..rules.rules.len()).map(|_| None).collect(),
            closures,
            members: Default::default(),
            preds: Default::default(),
            graphs: Default::default(),
            snap,
        }))
    }

    fn is_member(&mut self, rule: usize, s: u64) -> Result<bool> {
        if let Some(m) = self.members.get(&(rule, s)) {
            return Ok(*m);
        }
        let (Some(t), Some(closure)) = (self.rdf_type, self.closures[rule].as_ref()) else {
            return Ok(false);
        };
        let mut m = false;
        for k in self.snap.scan_keys(Perm::Spo, &[s, t])? {
            if closure.contains(&k[2]) {
                m = true;
                break;
            }
        }
        self.members.insert((rule, s), m);
        Ok(m)
    }

    /// [`Error::NotPermitted`] unless the quad `q` (ids of this state, `Id::UNDEF` for
    /// a term the store does not have) may be written. `pred` is the predicate's IRI.
    /// The answer depends on the quad's terms and on the subject's classes and the
    /// patterns at this state, never on whether the quad itself exists.
    pub fn check(&mut self, q: [Id; 4], pred: &str, graph: Option<&Term>) -> Result<()> {
        let rules = self.rules.clone();
        for (i, r) in rules.rules.iter().enumerate() {
            if r.write.is_all() {
                continue;
            }
            let p = &r.protection;
            let s = q[0].0;
            let matched = if p.classes.is_some() {
                // changing the class hierarchy below a protected class changes who is
                // protected: it needs the protection lifted too
                let edge = self.sub_class_of.is_some_and(|sc| q[1].0 == sc)
                    && self.closures[i]
                        .as_ref()
                        .is_some_and(|c| c.contains(&q[0].0) || c.contains(&q[2].0));
                edge || (p.covers_predicate(pred)
                    && p.covers_graph(graph)
                    && !q[0].is_undef()
                    && self.is_member(i, s)?)
            } else {
                p.covers_predicate(pred) && p.covers_graph(graph)
            };
            if !matched || r.write.allows(graph) {
                continue;
            }
            if p.pattern.is_some() && !q.iter().take(3).any(|x| x.is_undef()) {
                if self.passes[i].is_none() {
                    self.passes[i] = Some(passes(&self.snap, p, &rules.caller, &rules.limits)?);
                }
                if self.passes[i]
                    .as_ref()
                    .is_some_and(|ps| ps.passes(&[q[0].0, q[1].0, q[2].0, q[3].0]))
                {
                    continue;
                }
            }
            return Err(refused(&self.snap, q, pred));
        }
        Ok(())
    }

    /// [`check`](Self::check) for a quad of stored ids.
    pub fn check_ids(&mut self, q: [Id; 4]) -> Result<()> {
        let pred = match self.preds.get(&q[1].0) {
            Some(p) => p.clone(),
            None => {
                let p = match self.snap.term(q[1]) {
                    Some(Term::NamedNode(n)) => Some(n.into_string()),
                    _ => None,
                };
                self.preds.insert(q[1].0, p.clone());
                p
            }
        };
        let Some(pred) = pred else {
            return Ok(());
        };
        let graph = if q[3] == Id::DEFAULT_GRAPH {
            None
        } else {
            let snap = &self.snap;
            match self
                .graphs
                .entry(q[3].0)
                .or_insert_with(|| graph_term(snap, q[3]))
            {
                Some(t) => Some(t.clone()),
                None => return Ok(()),
            }
        };
        self.check(q, &pred, graph.as_ref())
    }
}

/// The refusal of a write of a protected triple. It names the triple the caller asked
/// for, never the protection, whose name or classes could tell more.
fn refused(snap: &Snapshot, q: [Id; 4], pred: &str) -> Error {
    let t = |id: Id| {
        snap.term(id)
            .map_or_else(|| "…".to_string(), |t| t.to_string())
    };
    Error::NotPermitted(format!(
        "write access to the triple {} <{pred}> {} required",
        t(q[0]),
        t(q[2])
    ))
}

#[cfg(test)]
mod graph_key_tests {
    use super::*;
    use crate::access::GraphRule;
    use oxrdf::NamedNode;

    fn rule(predicates: Option<&[&str]>, graphs: Option<Graphs>, read: Graphs) -> Rule {
        Rule {
            protection: Arc::new(Protection {
                name: "p".into(),
                predicates: predicates.map(|ps| ps.iter().map(|p| p.to_string()).collect()),
                classes: None,
                subclasses: false,
                graphs,
                pattern: None,
                prefixes: BTreeMap::new(),
                hide_inferences: false,
            }),
            read,
            write: Graphs::none(),
        }
    }

    fn rules(rules: Vec<Rule>) -> TripleRules {
        TripleRules {
            rules,
            caller: Caller::default(),
            limits: Limits::default(),
        }
    }

    /// The key names what is hidden in the graph asked about, whatever is hidden
    /// elsewhere or lifted there, and in whatever order the policy lists it.
    #[test]
    fn a_graph_key_covers_its_graph_alone() {
        let only = |g: &str| Graphs::Only(GraphRule::new([g], &[]));
        let g = Term::NamedNode(NamedNode::new_unchecked("urn:g"));
        let h = Term::NamedNode(NamedNode::new_unchecked("urn:h"));
        let ab = rule(Some(&["urn:a", "urn:b"]), None, Graphs::none());
        let ba = rule(Some(&["urn:b", "urn:a"]), None, Graphs::none());
        let in_h = rule(Some(&["urn:c"]), Some(only("urn:h")), Graphs::none());
        let every = rule(None, None, only("urn:g"));
        let base = rules(vec![ab.clone()]);
        let key = base.graph_key(Some(&g));
        assert!(key.is_some());
        assert_eq!(
            key,
            rules(vec![in_h.clone(), ba.clone()]).graph_key(Some(&g))
        );
        assert_ne!(key, rules(vec![in_h.clone(), ba]).graph_key(Some(&h)));
        assert_eq!(rules(vec![in_h]).graph_key(Some(&g)), None);
        assert_eq!(rules(vec![every.clone()]).graph_key(Some(&g)), None);
        assert_ne!(rules(vec![every]).graph_key(None), base.graph_key(None));
        assert_eq!(
            rules(vec![rule(None, None, Graphs::All)]).graph_key(None),
            None
        );
    }
}

//! The `shacl-af` profile: SHACL Advanced Features rules read from a shapes graph
//! (spec F23, Phase 5, roadmap item 838).
//!
//! The rules come from [`sparkles_shacl::rules`], with SPIN rules translated to SPARQL
//! rules ([`sparkles_shacl::spin`]). They run in groups of equal (shape `sh:order`, rule
//! `sh:order`), in ascending order. A group runs in rounds: each round evaluates every
//! rule of the group over the input graphs and the facts derived before the round, and
//! adds what it inferred at its end. A group ends when a round adds nothing, or after
//! one round with [`ShaclAf::one_pass`], which is the evaluation of TopBraid's rule
//! engine. A group that has not reached a fixed point after [`ShaclAf::max_rounds`]
//! rounds fails the run with an error that names its order.
//!
//! The rules read the state through an overlay of the run's snapshot that holds the
//! derived facts in the first input graph, so that targets, conditions, node
//! expressions and SPARQL queries see them as they see the input. The terms the rules
//! compute are interned in the run's write transaction, whose delta vocabulary the
//! overlay reads, and a template blank node of a SPARQL rule becomes one new blank node
//! per rule, template label and solution, so a rule that makes blank nodes reaches a
//! fixed point. A run reads the shapes graph into memory, and each round decodes the
//! nodes the rules produce, so the profile suits rule sets over data that fits a SHACL
//! validation.
//!
//! An incremental run with a [`crate::Cache`] maintains the inferences of the previous
//! run when its rules read only the edges of their focus nodes, evaluating the rules
//! again only at the nodes whose edges changed, and otherwise materializes in full with
//! the reason. The state a maintained run starts from lives in the cache, charged to
//! the cache's retained budget, and a run that cannot use it materializes in full.

use crate::budget::{Budget, Held, WorkingWarnings, table_bytes};
use crate::contract::FallbackReason;
use crate::terms::Terms;
use crate::{Derivation, InferredLimitExceeded, ReasonOptions, facts, graph, progress};
use anyhow::{Context as _, Result, bail};
use oxrdf::Term;
use rustc_hash::{FxHashMap, FxHashSet};
use sparkles_core::id::Id;
use sparkles_core::sparql::ctx::DEFAULT_GRAPH_IRI;
use sparkles_core::store::{Chunk, Snapshot, WriteTxn, parse_bnode_label};
use sparkles_shacl::rules::{Maintenance, Node, RuleData, RuleSchema};
use sparkles_shacl::{Shapes, ValidateOptions};
use std::mem::size_of;
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// The default of [`ShaclAf::max_rounds`].
pub const DEFAULT_MAX_ROUNDS: usize = 100;

/// The options of the `shacl-af` profile.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ShaclAf {
    /// The graphs the shapes and their rules are read from, by IRI
    /// (`urn:x-arq:DefaultGraph` is the default graph). Empty reads them from the input
    /// graphs, as TopBraid's `shaclinfer` does without a shapes file.
    pub shapes: Vec<String>,
    /// Run each group of rules once, so that its rules do not see each other's facts,
    /// rather than to a fixed point.
    pub one_pass: bool,
    /// The most rounds a group of rules may take to reach its fixed point.
    pub max_rounds: usize,
}

impl Default for ShaclAf {
    fn default() -> Self {
        ShaclAf {
            shapes: Vec::new(),
            one_pass: false,
            max_rounds: DEFAULT_MAX_ROUNDS,
        }
    }
}

impl ShaclAf {
    /// The profile's text form: `shacl-af`, then its options that differ from the
    /// defaults as `?shapes=IRI&mode=one-pass&max-rounds=N`, which
    /// [`Profile::from_str`](crate::Profile) reads back.
    pub fn text(&self) -> String {
        let mut params = Vec::new();
        for s in &self.shapes {
            params.push(format!("shapes={}", encode_option(s)));
        }
        if self.one_pass {
            params.push("mode=one-pass".into());
        }
        if self.max_rounds != DEFAULT_MAX_ROUNDS {
            params.push(format!("max-rounds={}", self.max_rounds));
        }
        if params.is_empty() {
            "shacl-af".into()
        } else {
            format!("shacl-af?{}", params.join("&"))
        }
    }

    /// Read the options after `shacl-af?`.
    pub fn parse_params(params: &str) -> Result<ShaclAf, String> {
        let mut out = ShaclAf::default();
        for p in params.split('&').filter(|p| !p.is_empty()) {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            match k {
                "shapes" if !v.is_empty() => out.shapes.push(decode_option(v)?),
                "mode" => match v {
                    "one-pass" => out.one_pass = true,
                    "fixpoint" | "fixed-point" => out.one_pass = false,
                    _ => return Err(format!("mode must be one-pass or fixpoint, not '{v}'")),
                },
                "max-rounds" => match v.parse::<usize>() {
                    Ok(n) if n > 0 => out.max_rounds = n,
                    _ => return Err(format!("max-rounds must be a positive number, not '{v}'")),
                },
                _ => return Err(format!("unknown option '{p}'")),
            }
        }
        Ok(out)
    }
}

/// An option value of the profile's text form, with `%` and `&` percent-encoded so that
/// a graph IRI with a query string survives.
pub fn encode_option(v: &str) -> String {
    v.replace('%', "%25").replace('&', "%26")
}

fn decode_option(v: &str) -> Result<String, String> {
    let mut out = String::with_capacity(v.len());
    let mut rest = v;
    while let Some(i) = rest.find('%') {
        out.push_str(&rest[..i]);
        let code = rest.get(i + 1..i + 3);
        let byte = code.and_then(|c| u8::from_str_radix(c, 16).ok());
        match byte {
            Some(b) if b.is_ascii() => out.push(b as char),
            _ => return Err(format!("a bad percent escape in '{v}'")),
        }
        rest = &rest[i + 3..];
    }
    out.push_str(rest);
    Ok(out)
}

/// One group of rules of a `shacl-af` run ([`crate::ReasonReport::rule_groups`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RuleGroup {
    /// the shapes' `sh:order`
    pub shape_order: f64,
    /// the rules' `sh:order`
    pub order: f64,
    /// the rules of the group
    pub rules: usize,
    /// the rounds the group took, the last of which added nothing unless the run was
    /// one pass
    pub rounds: usize,
}

/// The IRI of an input graph, as the SHACL data graph names it.
fn graph_iri(snap: &Snapshot, g: Id) -> Result<String> {
    if g == Id::DEFAULT_GRAPH {
        return Ok(DEFAULT_GRAPH_IRI.to_string());
    }
    match snap.term(g) {
        Some(Term::NamedNode(n)) => Ok(n.into_string()),
        other => bail!("an input graph has no IRI: {other:?}"),
    }
}

/// The bytes one derived fact holds in the overlay the rules read: a key in each of the
/// seven permutations of the snapshot's delta, with the nodes of its persistent sets.
const OVERLAY_FACT_BYTES: usize = 7 * 64;

/// Turns the nodes the rules produce into ids of the run's write transaction.
struct Interner<'t, 's> {
    txn: &'t mut WriteTxn<'s>,
    /// the blank node of each (rule, template label, solution)
    blanks: FxHashMap<(usize, String, Vec<Option<u64>>), Id>,
    /// the blank nodes that computed terms named, by round, rule and label: a query
    /// names its new blank nodes afresh in each execution, which the rule's evaluation
    /// keeps apart by label, and in each round
    labels: FxHashMap<(usize, usize, String), Id>,
}

impl Interner<'_, '_> {
    fn id(&mut self, round: usize, rule: usize, n: &Node) -> Result<u64> {
        Ok(match n {
            Node::Id(id) => id.0,
            Node::Term(Term::BlankNode(b)) => match parse_bnode_label(b.as_str()) {
                Some(id) => id.0,
                None => {
                    let k = (round, rule, b.as_str().to_string());
                    match self.labels.get(&k) {
                        Some(id) => id.0,
                        None => {
                            let id = self.txn.new_bnode();
                            self.labels.insert(k, id);
                            id.0
                        }
                    }
                }
            },
            Node::Term(t) => self.txn.intern(t)?.0,
            Node::Blank { label, solution } => {
                let mut key = Vec::with_capacity(solution.len());
                for s in solution {
                    key.push(match s {
                        Some(s) => Some(self.id(round, rule, s)?),
                        None => None,
                    });
                }
                let k = (rule, label.clone(), key);
                match self.blanks.get(&k) {
                    Some(id) => id.0,
                    None => {
                        let id = self.txn.new_bnode();
                        self.blanks.insert(k, id);
                        id.0
                    }
                }
            }
        })
    }
}

/// What a run reads besides the data: the shapes and the analysis of their rules.
struct Program {
    shapes: Arc<Shapes>,
    plan: Arc<Plan>,
    /// the IRIs of the input graphs
    iris: Vec<String>,
    /// the ids of the nodes that describe the shapes, when the shapes are read from the
    /// input graphs
    schema_nodes: FxHashSet<u64>,
    /// a digest of the shapes graphs, when they are not the input graphs
    shapes_digest: Option<u64>,
}

/// Read the shapes of a run.
fn program(snap: &Snapshot, cfg: &ShaclAf, graphs: &[Id]) -> Result<Program> {
    let iris = graphs
        .iter()
        .map(|&g| graph_iri(snap, g))
        .collect::<Result<Vec<_>>>()?;
    let shape_graphs = if cfg.shapes.is_empty() {
        iris.clone()
    } else {
        cfg.shapes.clone()
    };
    let data_type_graphs: &[String] = if cfg.shapes.is_empty() { &[] } else { &iris };
    let (shapes, schema) = Shapes::for_rules_schema(snap, &shape_graphs, data_type_graphs, &[])
        .context("reading the shapes")?;
    let rules = shapes.rules().context("reading the SHACL rules")?;
    let plan = Plan::new(&shapes, rules, cfg, schema.spin);
    let (schema_nodes, shapes_digest) = if cfg.shapes.is_empty() {
        let ids = schema
            .nodes
            .iter()
            .filter_map(|t| snap.lookup_term(t).map(|id| id.0))
            .collect();
        (ids, None)
    } else {
        (
            FxHashSet::default(),
            Some(shapes_digest(snap, &cfg.shapes)?),
        )
    };
    Ok(Program {
        shapes: Arc::new(shapes),
        plan: Arc::new(plan),
        iris,
        schema_nodes,
        shapes_digest,
    })
}

/// A digest of the triples of the shapes graphs `graphs`, in a canonical order.
fn shapes_digest(snap: &Snapshot, graphs: &[String]) -> Result<u64> {
    use std::hash::{Hash, Hasher};
    let mut lines = Vec::new();
    for iri in graphs {
        let Some(g) = sparkles_core::validation::graph_id(snap, iri) else {
            lines.push(format!("absent {iri}"));
            continue;
        };
        snap.scan(sparkles_core::index::Perm::Gspo, &[g.0], |c| {
            match c {
                Chunk::Block(b, s, e) => lines.extend((s..e).map(|i| {
                    format!("{} {} {} {}", g.0, b.cols[1][i], b.cols[2][i], b.cols[3][i])
                })),
                Chunk::Row(k) => lines.push(format!("{} {} {} {}", g.0, k[1], k[2], k[3])),
            }
            Ok(true)
        })?;
    }
    lines.sort_unstable();
    let mut h = rustc_hash::FxHasher::default();
    lines.hash(&mut h);
    Ok(h.finish())
}

/// Derive as [`derive_for_cache`] does, without the reason.
#[cfg(test)]
pub(crate) fn derive_kept(
    txn: &mut WriteTxn<'_>,
    snap: Arc<Snapshot>,
    cfg: &ShaclAf,
    graphs: &[Id],
    opts: &ReasonOptions,
    keep: bool,
) -> Result<(Derivation, Vec<RuleGroup>, Option<Kept>)> {
    derive_for_cache(txn, snap, cfg, graphs, opts, keep).map(|(d, g, k, _)| (d, g, k))
}

/// A full run: its derivation and groups, what it keeps for a maintained run, and why
/// the rules cannot be maintained.
pub(crate) type Derived = (Derivation, Vec<RuleGroup>, Option<Kept>, Option<String>);

/// Derive the closure of the `shacl-af` rules over the input graphs `graphs` of `snap`,
/// the state `txn` holds. When `keep` is set, keep what a maintained run of the rules
/// starts from if the rules can be maintained ([`Plan::reason`]), and return why not
/// otherwise.
pub(crate) fn derive_for_cache(
    txn: &mut WriteTxn<'_>,
    snap: Arc<Snapshot>,
    cfg: &ShaclAf,
    graphs: &[Id],
    opts: &ReasonOptions,
    keep: bool,
) -> Result<Derived> {
    progress(opts, 0.0, "reading the shapes graph");
    let base_snap = snap.clone();
    // the terms the rules compute go to the transaction's delta vocabulary, which a
    // snapshot reads only up to its length when it was taken: the run's view reads all
    let snap = {
        let mut s = (*snap).clone();
        s.dvocab_len = u64::MAX;
        Arc::new(s)
    };
    let budget = Budget::with_parent(opts.max_memory, opts.memory_parent.clone());
    let base = Arc::new(facts::Base::new(snap.clone(), graphs)?);
    let mut g = graph::Graph::with_base_in(base.clone(), &budget)?;
    let terms = Terms::new_in(snap.clone(), &budget)?;
    let warnings = WorkingWarnings::new(&budget);
    let Some(&first) = graphs.first() else {
        bail!("the shacl-af profile has no input graph to read");
    };
    let program = program(&snap, cfg, graphs)?;
    let shapes = program.shapes.clone();
    let iris = &program.iris;
    let rules = shapes.rules().context("reading the SHACL rules")?;
    let blocker = if keep {
        program.plan.reason.clone()
    } else {
        None
    };
    let keep = keep && program.plan.reason.is_none();
    let vopts = validate_options(opts, &budget);
    let mut interner = Interner {
        txn,
        blanks: FxHashMap::default(),
        labels: FxHashMap::default(),
    };
    let cancelled = || {
        opts.cancel
            .as_ref()
            .is_some_and(|c| c.load(Ordering::Relaxed))
    };
    let mut overlay = snap.clone();
    let mut overlay_held = Held::new(&budget);
    let mut rounds = 0usize;
    let mut groups = Vec::new();
    let mut kept_groups: Vec<GroupState> = Vec::new();
    let mut kept_held = Held::new(&budget);
    let mut at = 0usize;
    while at < rules.len() {
        let key = rules[at].key();
        let end = at + rules[at..].iter().take_while(|r| r.key() == key).count();
        let group = at..end;
        at = end;
        let order = if key.0 == 0.0 {
            format!("{}", key.1)
        } else {
            format!("{} of shapes of order {}", key.1, key.0)
        };
        let mut round = 0usize;
        // the inferences of each rule and focus node in the group's last round
        let mut last: Outputs = FxHashMap::default();
        loop {
            if rounds >= opts.max_iterations {
                bail!(
                    "SHACL rule evaluation did not reach a fixed point within {} total iterations \
                     ({} triples derived so far)",
                    opts.max_iterations,
                    g.derived_len()
                );
            }
            if round == cfg.max_rounds {
                bail!(
                    "the SHACL rules of order {order} did not reach a fixed point within {} \
                     rounds ({} triples derived so far); raise max-rounds or check the rules \
                     for ones that keep making new nodes",
                    cfg.max_rounds,
                    g.derived_len()
                );
            }
            if cancelled() {
                bail!("reasoning cancelled");
            }
            budget.check()?;
            progress(
                opts,
                0.1 + 0.7 * (1.0 - 1.0 / (rounds as f32 + 1.0)),
                &format!(
                    "SHACL rules of order {order}, round {} ({} derived)",
                    round + 1,
                    g.derived_len()
                ),
            );
            let data = RuleData::new(overlay.clone(), &shapes, Some(&iris[0]), &iris[1..], &vopts)?;
            let session = data.session(&shapes)?;
            let mut found: rustc_hash::FxHashSet<[u64; 3]> = Default::default();
            let mut found_held = Held::new(&budget);
            let mut outs: Outputs = FxHashMap::default();
            let mut outs_held = Held::new(&budget);
            let derived = g.derived_len();
            for ri in group.clone() {
                let rule = &rules[ri];
                session
                    .run_focused(rule, &mut |f, [s, p, o]| {
                        let t = [
                            interner.id(rounds, ri, &s)?,
                            interner.id(rounds, ri, &p)?,
                            interner.id(rounds, ri, &o)?,
                        ];
                        if keep {
                            outs_held.try_grow(OUTPUT_BYTES)?;
                            outs.entry((ri as u32, f.0)).or_default().push(t);
                        }
                        if !found.contains(&t) && !g.contains(&t) {
                            if derived + found.len() >= opts.max_inferred {
                                return Err(InferredLimitExceeded {
                                    limit: opts.max_inferred,
                                    context: format!(" (SHACL rules of order {order})"),
                                }
                                .into());
                            }
                            // the entry and its share of the table's slack
                            found_held.try_grow(2 * size_of::<[u64; 3]>())?;
                            found.insert(t);
                        }
                        Ok(())
                    })
                    .with_context(|| format!("the SHACL rule {}", rule.node))?;
            }
            drop(session);
            drop(data);
            let mut found: Vec<[u64; 3]> = found.into_iter().collect();
            found.sort_unstable();
            round += 1;
            rounds += 1;
            let added = g.try_add_batch(found.iter().copied())?;
            if added > 0 {
                overlay_held.try_grow(added * OVERLAY_FACT_BYTES)?;
                let quads: Vec<[Id; 4]> = found
                    .iter()
                    .map(|t| [Id(t[0]), Id(t[1]), Id(t[2]), first])
                    .collect();
                overlay = Arc::new(overlay.with_overlay(&quads, false)?);
            }
            drop(found_held);
            if keep {
                last = outs;
                kept_held = outs_held;
            }
            if added == 0 || cfg.one_pass {
                break;
            }
        }
        if keep {
            kept_groups.push(GroupState::from_outputs(last));
        }
        groups.push(RuleGroup {
            shape_order: key.0,
            order: key.1,
            rules: group.len(),
            rounds: round,
        });
    }
    budget.check_peak()?;
    let kept = if keep {
        let Interner { blanks, .. } = interner;
        Some(Kept::new(
            base_snap,
            sub_class_of_id(&snap),
            cfg.clone(),
            graphs.to_vec(),
            program,
            kept_groups,
            blanks,
        ))
    } else {
        None
    };
    drop(kept_held);
    let d = Derivation {
        graph: g,
        terms,
        rules: rules.len(),
        iterations: rounds,
        warnings,
        budget,
        defaults: None,
        base_scans: base.scans(),
        threads: 1,
    };
    Ok((d, groups, kept, blocker))
}

/// The id of `rdfs:subClassOf` in `snap`.
fn sub_class_of_id(snap: &Snapshot) -> Option<u64> {
    snap.lookup_term(&Term::NamedNode(
        oxrdf::vocab::rdfs::SUB_CLASS_OF.into_owned(),
    ))
    .map(|id| id.0)
}

fn validate_options(opts: &ReasonOptions, budget: &Arc<Budget>) -> ValidateOptions {
    ValidateOptions {
        cancel: opts.cancel.clone(),
        query_memory: opts.max_memory.map(|m| m as u64),
        query_memory_parent: (opts.max_memory.is_some() || opts.memory_parent.is_some())
            .then(|| budget.query_parent()),
        ..Default::default()
    }
}

/// The bytes one inference of one rule at one focus node takes while a run collects
/// them: the triple, and its share of the map that groups them.
const OUTPUT_BYTES: usize = 2 * size_of::<[u64; 3]>();

/// The inferences of each rule (by its index) and focus node.
type Outputs = FxHashMap<(u32, u64), Vec<[u64; 3]>>;

/// How the rules of a shapes graph are maintained.
#[derive(Debug)]
pub(crate) struct Plan {
    /// the groups of rules, in the order they run
    groups: Vec<GroupPlan>,
    /// why the rules cannot be maintained, when they cannot
    pub(crate) reason: Option<String>,
    /// some rule reads the class hierarchy
    classes: bool,
}

#[derive(Debug)]
struct GroupPlan {
    rules: std::ops::Range<usize>,
    /// the group's rules read what they infer, so the group is evaluated to its fixed
    /// point; otherwise once, over what the earlier groups left
    recursive: bool,
}

/// The most groups a maintained run keeps apart.
const MAX_MAINTAINED_GROUPS: usize = 64;

impl Plan {
    fn new(
        shapes: &Shapes,
        rules: &[sparkles_shacl::rules::Rule],
        cfg: &ShaclAf,
        spin: bool,
    ) -> Plan {
        let mut plan = Plan {
            groups: Vec::new(),
            reason: None,
            classes: false,
        };
        if spin {
            plan.reason =
                Some("SPIN rules are translated with the types of the data graph".to_string());
            return plan;
        }
        let mut found = Vec::with_capacity(rules.len());
        for r in rules {
            match r.maintenance(shapes) {
                Ok(m) => {
                    plan.classes |= m.classes;
                    found.push(m);
                }
                Err(e) => {
                    plan.reason = Some(format!("the SHACL rule {}: {e}", r.node));
                    return plan;
                }
            }
        }
        let mut at = 0usize;
        while at < rules.len() {
            let key = rules[at].key();
            let end = at + rules[at..].iter().take_while(|r| r.key() == key).count();
            let ms = &found[at..end];
            let feeds = !cfg.one_pass
                && ms
                    .iter()
                    .any(|w| ms.iter().any(|r| Maintenance::feeds(w, r)));
            if feeds && ms.iter().any(|m| !m.monotone) {
                plan.reason = Some(format!(
                    "the SHACL rules of order {} read what they infer and are not monotonic",
                    key.1
                ));
                return plan;
            }
            plan.groups.push(GroupPlan {
                rules: at..end,
                recursive: feeds,
            });
            at = end;
        }
        if plan.groups.len() > MAX_MAINTAINED_GROUPS {
            plan.reason = Some(format!(
                "the rules form more than {MAX_MAINTAINED_GROUPS} groups of sh:order"
            ));
        }
        plan
    }
}

/// The inferences of one group of rules.
#[derive(Default)]
struct GroupState {
    /// the triples each rule (by its index) infers at each focus node, sorted
    outputs: FxHashMap<(u32, u64), Box<[[u64; 3]]>>,
    /// the number of rules and focus nodes that infer each triple
    counts: FxHashMap<[u64; 3], u32>,
}

impl GroupState {
    fn from_outputs(outs: Outputs) -> GroupState {
        let mut st = GroupState::default();
        for (k, mut v) in outs {
            v.sort_unstable();
            v.dedup();
            for t in &v {
                *st.counts.entry(*t).or_default() += 1;
            }
            st.outputs.insert(k, v.into_boxed_slice());
        }
        st
    }
}

/// What a `shacl-af` run keeps for the next run to maintain: the inferences of each rule
/// at each focus node, grouped as the rules run, and the blank nodes the rules made.
pub(crate) struct Kept {
    /// the snapshot the inferences are of, whose input graphs the next run compares
    pub(crate) snap: Arc<Snapshot>,
    pub(crate) cfg: ShaclAf,
    pub(crate) graphs: Vec<Id>,
    program: Program,
    groups: Vec<GroupState>,
    /// the blank node of each (rule, template label, solution)
    blanks: FxHashMap<(usize, String, Vec<Option<u64>>), Id>,
    /// every inferred triple, with the groups that infer it as bits
    owners: FxHashMap<[u64; 3], u64>,
    /// the inferred triples by their subject and object
    adj: FxHashMap<u64, Vec<[u64; 3]>>,
    /// the id of `rdfs:subClassOf`, when the store has it
    sub_class_of: Option<u64>,
    /// the inferred `rdfs:subClassOf` triples, which class targets read at every node
    subclass: FxHashSet<[u64; 3]>,
    /// the inferred triples whose presence a maintained run changed, while it runs
    changed: Option<FxHashSet<[u64; 3]>>,
}

impl std::fmt::Debug for Kept {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Kept")
            .field("commit", &self.snap.commit)
            .field("cfg", &self.cfg)
            .field("graphs", &self.graphs)
            .field("inferred", &self.owners.len())
            .finish_non_exhaustive()
    }
}

impl Kept {
    fn new(
        snap: Arc<Snapshot>,
        sub_class_of: Option<u64>,
        cfg: ShaclAf,
        graphs: Vec<Id>,
        program: Program,
        groups: Vec<GroupState>,
        blanks: FxHashMap<(usize, String, Vec<Option<u64>>), Id>,
    ) -> Kept {
        let mut k = Kept {
            snap,
            cfg,
            graphs,
            program,
            groups: Vec::new(),
            blanks,
            owners: FxHashMap::default(),
            adj: FxHashMap::default(),
            sub_class_of,
            subclass: FxHashSet::default(),
            changed: None,
        };
        for (i, g) in groups.iter().enumerate() {
            for t in g.counts.keys() {
                k.own(*t, i);
            }
        }
        k.groups = groups;
        k
    }

    /// The triples the rules infer, those of the input graphs included.
    #[cfg(test)]
    pub(crate) fn inferred(&self) -> impl Iterator<Item = &[u64; 3]> {
        self.owners.keys()
    }

    /// The number of triples the rules infer, those of the input graphs included.
    pub(crate) fn inferred_len(&self) -> usize {
        self.owners.len()
    }

    /// Whether the rules infer `t`.
    pub(crate) fn infers(&self, t: &[u64; 3]) -> bool {
        self.owners.contains_key(t)
    }

    /// The inferred triples whose presence the last maintained run changed: those it
    /// added or removed, and some it removed and added again.
    pub(crate) fn take_changed(&mut self) -> FxHashSet<[u64; 3]> {
        self.changed.take().unwrap_or_default()
    }

    /// The heap the state holds, by the capacities of its tables, without the shapes,
    /// which the run reads again.
    pub(crate) fn heap_bytes(&self) -> usize {
        let triple = size_of::<[u64; 3]>();
        let mut n = table_bytes(self.owners.capacity(), size_of::<([u64; 3], u64)>())
            + table_bytes(self.subclass.capacity(), triple)
            + table_bytes(self.adj.capacity(), size_of::<(u64, Vec<[u64; 3]>)>())
            + table_bytes(
                self.blanks.capacity(),
                size_of::<((usize, String, Vec<Option<u64>>), Id)>(),
            )
            + self.groups.capacity() * size_of::<GroupState>();
        n += self
            .adj
            .values()
            .map(|v| v.capacity() * triple)
            .sum::<usize>();
        n += self
            .blanks
            .keys()
            .map(|(_, l, s)| l.capacity() + s.capacity() * size_of::<Option<u64>>())
            .sum::<usize>();
        for g in &self.groups {
            n += table_bytes(
                g.outputs.capacity(),
                size_of::<((u32, u64), Box<[[u64; 3]]>)>(),
            ) + table_bytes(g.counts.capacity(), size_of::<([u64; 3], u32)>());
            n += g.outputs.values().map(|v| v.len() * triple).sum::<usize>();
        }
        n
    }

    /// Record that group `gi` infers `t`.
    fn own(&mut self, t: [u64; 3], gi: usize) {
        let e = self.owners.entry(t).or_insert(0);
        if *e == 0 {
            if let Some(c) = self.changed.as_mut() {
                c.insert(t);
            }
            if Some(t[1]) == self.sub_class_of {
                self.subclass.insert(t);
            }
            self.adj.entry(t[0]).or_default().push(t);
            if t[2] != t[0] {
                self.adj.entry(t[2]).or_default().push(t);
            }
        }
        *e |= 1 << gi;
    }

    /// Record that group `gi` no longer infers `t`.
    fn disown(&mut self, t: [u64; 3], gi: usize) {
        let Some(e) = self.owners.get_mut(&t) else {
            return;
        };
        *e &= !(1u64 << gi);
        if *e != 0 {
            return;
        }
        if let Some(c) = self.changed.as_mut() {
            c.insert(t);
        }
        self.owners.remove(&t);
        self.subclass.remove(&t);
        for n in [t[0], t[2]] {
            if let Some(v) = self.adj.get_mut(&n) {
                if let Some(i) = v.iter().position(|x| *x == t) {
                    v.swap_remove(i);
                }
                if v.is_empty() {
                    self.adj.remove(&n);
                }
            }
            if t[0] == t[2] {
                break;
            }
        }
    }

    fn owned_by(&self, t: &[u64; 3], mask: u64) -> bool {
        self.owners.get(t).is_some_and(|o| o & mask != 0)
    }
}

/// Why a maintained run gave way to a full run.
#[derive(Debug)]
pub(crate) struct Fallback(pub(crate) String);

const OPTIONS_CHANGED: &str = "the profile's options changed";
const GRAPHS_CHANGED: &str = "the input graphs changed";
const STORE_REWRITTEN: &str = "the store was rewritten since the previous run";
const SHAPES_CHANGED: &str = "the shapes changed";

impl Fallback {
    /// The reason of the contract: a change of the options or the shapes is a change of
    /// the program, and the other reasons keep their words.
    pub(crate) fn reason(self) -> FallbackReason {
        match self.0.as_str() {
            OPTIONS_CHANGED | SHAPES_CHANGED => FallbackReason::ProgramChanged,
            GRAPHS_CHANGED => FallbackReason::InputsChanged,
            _ => FallbackReason::Other(self.0),
        }
    }
}

/// The result of a maintained run.
pub(crate) type Maintained = (Derivation, Vec<RuleGroup>, Kept);

/// The changes of the union of the input graphs since the kept state, as triples.
#[derive(Default, Debug)]
pub(crate) struct BaseChanges {
    pub(crate) added: Vec<[u64; 3]>,
    pub(crate) removed: Vec<[u64; 3]>,
}

/// Maintain the inferences of `kept` over `snap`, whose input graphs differ from those of
/// `kept.snap` by `changes`. The rules are evaluated again at the nodes the changes
/// touch: a group that reads what it infers deletes what the removed triples may have
/// supported and derives it again where it still holds (DRed), and other groups count
/// the rules and focus nodes that infer each triple. `Ok(Err)` says why the run must be
/// a full one, and returns nothing of `kept`, which the caller drops.
pub(crate) fn maintain(
    txn: &mut WriteTxn<'_>,
    snap: Arc<Snapshot>,
    mut kept: Kept,
    cfg: &ShaclAf,
    graphs: &[Id],
    changes: &BaseChanges,
    opts: &ReasonOptions,
) -> Result<std::result::Result<Maintained, Fallback>> {
    let fallback = |m: String| Ok(Err(Fallback(m)));
    if &kept.cfg != cfg {
        return fallback(OPTIONS_CHANGED.into());
    }
    if kept.graphs != graphs {
        return fallback(GRAPHS_CHANGED.into());
    }
    if !Arc::ptr_eq(&kept.snap.generation, &snap.generation) {
        return fallback(STORE_REWRITTEN.into());
    }
    if let Some(r) = &kept.program.plan.reason {
        return fallback(r.clone());
    }
    if let Some(d) = kept.program.shapes_digest
        && shapes_digest(&snap, &cfg.shapes)? != d
    {
        return fallback(SHAPES_CHANGED.into());
    }
    let base_snap = snap.clone();
    let snap = {
        let mut s = (*snap).clone();
        s.dvocab_len = u64::MAX;
        Arc::new(s)
    };
    let sub_class_of = sub_class_of_id(&snap);
    if kept.sub_class_of.is_none() {
        // no inferred triple had the predicate when the state was kept
        kept.sub_class_of = sub_class_of;
    }
    let classes = kept.program.plan.classes;
    if cfg.shapes.is_empty() {
        for t in changes.added.iter().chain(&changes.removed) {
            if kept.program.schema_nodes.contains(&t[0]) {
                return fallback(SHAPES_CHANGED.into());
            }
            if let (Some(Term::NamedNode(p)), Some(o)) = (snap.term(Id(t[1])), snap.term(Id(t[2])))
                && RuleSchema::schema_triple(p.as_str(), &o)
            {
                return fallback(SHAPES_CHANGED.into());
            }
        }
    }
    if classes
        && changes
            .added
            .iter()
            .chain(&changes.removed)
            .any(|t| Some(t[1]) == sub_class_of)
    {
        return fallback("the class hierarchy changed".into());
    }
    progress(opts, 0.1, "maintaining the SHACL rules");
    let budget = Budget::with_parent(opts.max_memory, opts.memory_parent.clone());
    // the state the run updates in place is charged to it while it runs
    let _kept_held = Held::try_new(&budget, kept.heap_bytes())?;
    kept.changed = Some(FxHashSet::default());
    let base = Arc::new(facts::Base::new(snap.clone(), graphs)?);
    let Some(&first) = graphs.first() else {
        bail!("the shacl-af profile has no input graph to read");
    };
    let vopts = validate_options(opts, &budget);
    let shapes = kept.program.shapes.clone();
    let plan = kept.program.plan.clone();
    let rules = shapes.rules().context("reading the SHACL rules")?;
    let iris = kept.program.iris.clone();
    let blanks = std::mem::take(&mut kept.blanks);
    let mut interner = Interner {
        txn,
        blanks,
        labels: FxHashMap::default(),
    };
    let mut cx = Maint {
        kept: &mut kept,
        base: &base,
        snap: &snap,
        shapes: &shapes,
        rules,
        iris: &iris,
        vopts: &vopts,
        first,
        classes,
        opts,
        cfg,
        rounds: 0,
        budget: &budget,
    };
    // the changes of the state the next group reads: the input graphs and the
    // inferences of the groups so far
    let mut ins: FxHashSet<[u64; 3]> = changes.added.iter().copied().collect();
    let mut del: FxHashSet<[u64; 3]> = changes.removed.iter().copied().collect();
    let mut report = Vec::with_capacity(plan.groups.len());
    for (gi, gp) in plan.groups.iter().enumerate() {
        if opts
            .cancel
            .as_ref()
            .is_some_and(|c| c.load(Ordering::Relaxed))
        {
            bail!("reasoning cancelled");
        }
        budget.check()?;
        let r = if gp.recursive {
            cx.recursive(&mut interner, gi, gp, &ins, &del)?
        } else {
            cx.once(&mut interner, gi, gp, &ins, &del)?
        };
        let (changed, rounds) = match r {
            Ok(r) => r,
            Err(f) => return Ok(Err(f)),
        };
        if classes && changed.keys().any(|t| Some(t[1]) == sub_class_of) {
            return fallback("the rules changed the class hierarchy".into());
        }
        // the state after this group: the input graphs, the earlier groups' inferences
        // and this group's
        let lower = (1u64 << gi) - 1;
        let bit = 1u64 << gi;
        let mut next_ins = FxHashSet::default();
        let mut next_del = FxHashSet::default();
        let candidates: Vec<[u64; 3]> = ins
            .iter()
            .chain(del.iter())
            .chain(changed.keys())
            .copied()
            .collect();
        for t in candidates {
            let in_before_now = cx.in_base(&t)? || cx.kept.owned_by(&t, lower);
            let in_before_then = if ins.contains(&t) {
                false
            } else if del.contains(&t) {
                true
            } else {
                in_before_now
            };
            let out_now = cx.kept.owned_by(&t, bit);
            let out_then = changed.get(&t).copied().unwrap_or(out_now);
            match (in_before_then || out_then, in_before_now || out_now) {
                (false, true) => {
                    next_ins.insert(t);
                }
                (true, false) => {
                    next_del.insert(t);
                }
                _ => {}
            }
        }
        ins = next_ins;
        del = next_del;
        report.push(RuleGroup {
            shape_order: rules[gp.rules.start].key().0,
            order: rules[gp.rules.start].key().1,
            rules: gp.rules.len(),
            rounds,
        });
    }
    let rounds = cx.rounds;
    // the inferred triples that the input graphs do not hold
    let mut derived = Vec::with_capacity(kept.owners.len());
    for t in kept.owners.keys() {
        if !base.contains(t)? {
            derived.push(*t);
        }
    }
    if derived.len() > opts.max_inferred {
        return fallback(format!(
            "the rules infer more than {} triples",
            opts.max_inferred
        ));
    }
    derived.sort_unstable();
    let mut g = graph::Graph::with_base_in(base.clone(), &budget)?;
    g.try_add_batch(derived.iter().copied())?;
    let Interner { blanks, .. } = interner;
    kept.blanks = blanks;
    kept.snap = base_snap;
    budget.check_peak()?;
    let terms = Terms::new_in(snap.clone(), &budget)?;
    let warnings = WorkingWarnings::new(&budget);
    let d = Derivation {
        graph: g,
        terms,
        rules: rules.len(),
        iterations: rounds,
        warnings,
        budget,
        defaults: None,
        base_scans: base.scans(),
        threads: 1,
    };
    Ok(Ok((d, report, kept)))
}

/// The state of a maintained run.
struct Maint<'a, 'k> {
    kept: &'k mut Kept,
    base: &'a facts::Base,
    snap: &'a Arc<Snapshot>,
    shapes: &'a Shapes,
    rules: &'a [sparkles_shacl::rules::Rule],
    iris: &'a [String],
    vopts: &'a ValidateOptions,
    first: Id,
    /// some rule reads the class hierarchy
    classes: bool,
    opts: &'a ReasonOptions,
    cfg: &'a ShaclAf,
    /// the rounds of evaluation so far
    rounds: usize,
    budget: &'a Arc<Budget>,
}

/// The inferred triples a group's run changed, with whether the group inferred each
/// before the run, and the rounds it took.
type GroupChange = (FxHashMap<[u64; 3], bool>, usize);

fn endpoints(t: &[u64; 3]) -> [u64; 2] {
    [t[0], t[2]]
}

impl Maint<'_, '_> {
    fn in_base(&self, t: &[u64; 3]) -> Result<bool> {
        self.base.contains(t)
    }

    /// Evaluate the rules of a group at the nodes `focus`, over the input graphs and the
    /// inferred triples `visible` keeps, and return what each rule infers at each node.
    fn eval(
        &mut self,
        interner: &mut Interner<'_, '_>,
        gp: &GroupPlan,
        focus: &[u64],
        visible: &dyn Fn(&Kept, &[u64; 3]) -> bool,
    ) -> Result<std::result::Result<Outputs, Fallback>> {
        if self.rounds >= self.opts.max_iterations {
            return Ok(Err(Fallback(format!(
                "the maintained run passed {} iterations",
                self.opts.max_iterations
            ))));
        }
        self.rounds += 1;
        // the inferred triples the evaluation at these nodes reads: their edges, and the
        // class hierarchy
        let mut quads: FxHashSet<[Id; 4]> = FxHashSet::default();
        let mut held = Held::new(self.budget);
        for f in focus {
            if let Some(ts) = self.kept.adj.get(f) {
                for t in ts {
                    if visible(self.kept, t) {
                        held.try_grow(OVERLAY_FACT_BYTES)?;
                        quads.insert([Id(t[0]), Id(t[1]), Id(t[2]), self.first]);
                    }
                }
            }
        }
        if self.classes {
            for t in &self.kept.subclass {
                if visible(self.kept, t) {
                    quads.insert([Id(t[0]), Id(t[1]), Id(t[2]), self.first]);
                }
            }
        }
        let mut quads: Vec<[Id; 4]> = quads.into_iter().collect();
        quads.sort_unstable();
        let overlay = Arc::new(self.snap.with_overlay(&quads, false)?);
        let data = RuleData::new(
            overlay,
            self.shapes,
            Some(&self.iris[0]),
            &self.iris[1..],
            self.vopts,
        )?;
        let session = data.session(self.shapes)?;
        let candidates: Vec<Id> = focus.iter().map(|&f| Id(f)).collect();
        let mut outs: Outputs = FxHashMap::default();
        let round = self.rounds;
        for ri in gp.rules.clone() {
            let rule = &self.rules[ri];
            session
                .run_at(rule, &candidates, &mut |f, [s, p, o]| {
                    let t = [
                        interner.id(round, ri, &s)?,
                        interner.id(round, ri, &p)?,
                        interner.id(round, ri, &o)?,
                    ];
                    held.try_grow(OUTPUT_BYTES)?;
                    outs.entry((ri as u32, f.0)).or_default().push(t);
                    Ok(())
                })
                .with_context(|| format!("the SHACL rule {}", rule.node))?;
        }
        for v in outs.values_mut() {
            v.sort_unstable();
            v.dedup();
        }
        Ok(Ok(outs))
    }

    /// Replace what rule `ri` infers at node `f` with `new`, and call `changed` with each
    /// triple whose count of inferring rules and nodes went from or to 0, before the
    /// change.
    fn replace(
        &mut self,
        gi: usize,
        key: (u32, u64),
        new: Vec<[u64; 3]>,
        changed: &mut dyn FnMut(&Kept, [u64; 3], bool),
    ) {
        let old = self.kept.groups[gi]
            .outputs
            .remove(&key)
            .unwrap_or_default();
        let (mut i, mut j) = (0, 0);
        while i < old.len() || j < new.len() {
            let ord = match (old.get(i), new.get(j)) {
                (Some(a), Some(b)) => a.cmp(b),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, _) => std::cmp::Ordering::Greater,
            };
            match ord {
                std::cmp::Ordering::Equal => {
                    i += 1;
                    j += 1;
                }
                std::cmp::Ordering::Less => {
                    let t = old[i];
                    i += 1;
                    let c = self.kept.groups[gi].counts.entry(t).or_default();
                    *c -= 1;
                    if *c == 0 {
                        self.kept.groups[gi].counts.remove(&t);
                        changed(self.kept, t, true);
                        self.kept.disown(t, gi);
                    }
                }
                std::cmp::Ordering::Greater => {
                    let t = new[j];
                    j += 1;
                    let c = self.kept.groups[gi].counts.entry(t).or_default();
                    *c += 1;
                    if *c == 1 {
                        changed(self.kept, t, false);
                        self.kept.own(t, gi);
                    }
                }
            }
        }
        if !new.is_empty() {
            self.kept.groups[gi]
                .outputs
                .insert(key, new.into_boxed_slice());
        }
    }

    /// Maintain a group that does not read what it infers: evaluate it again, over what
    /// the earlier groups left, at the nodes whose edges changed.
    fn once(
        &mut self,
        interner: &mut Interner<'_, '_>,
        gi: usize,
        gp: &GroupPlan,
        ins: &FxHashSet<[u64; 3]>,
        del: &FxHashSet<[u64; 3]>,
    ) -> Result<std::result::Result<GroupChange, Fallback>> {
        let mut changed: FxHashMap<[u64; 3], bool> = FxHashMap::default();
        let mut focus: Vec<u64> = ins.iter().chain(del).flat_map(endpoints).collect();
        focus.sort_unstable();
        focus.dedup();
        if focus.is_empty() {
            return Ok(Ok((changed, 0)));
        }
        let lower = (1u64 << gi) - 1;
        let outs = match self.eval(interner, gp, &focus, &|k, t| k.owned_by(t, lower))? {
            Ok(o) => o,
            Err(f) => return Ok(Err(f)),
        };
        let mut outs = outs;
        for ri in gp.rules.clone() {
            for &f in &focus {
                let new = outs.remove(&(ri as u32, f)).unwrap_or_default();
                self.replace(gi, (ri as u32, f), new, &mut |_, t, before| {
                    changed.entry(t).or_insert(before);
                });
            }
        }
        changed.retain(|t, before| *before != self.kept.owned_by(t, 1 << gi));
        Ok(Ok((changed, 1)))
    }

    /// Maintain a group that reads what it infers, to its fixed point: delete what the
    /// removed triples may support, keep what other rules and nodes still infer, and
    /// evaluate the rules again at every node whose edges changed until nothing does.
    fn recursive(
        &mut self,
        interner: &mut Interner<'_, '_>,
        gi: usize,
        gp: &GroupPlan,
        ins: &FxHashSet<[u64; 3]>,
        del: &FxHashSet<[u64; 3]>,
    ) -> Result<std::result::Result<GroupChange, Fallback>> {
        let bit = 1u64 << gi;
        let lower = bit - 1;
        let mut changed: FxHashMap<[u64; 3], bool> = FxHashMap::default();
        // the triples deleted for now, whose support is in doubt
        let mut doubt: FxHashSet<[u64; 3]> = FxHashSet::default();
        let mut dirty: FxHashSet<u64> = FxHashSet::default();
        let mut queue: Vec<u64> = Vec::new();
        for t in del {
            queue.extend(endpoints(t));
            if self.kept.owned_by(t, bit) {
                doubt.insert(*t);
            }
        }
        // delete: every inference at a node whose edges lost a triple is in doubt, and
        // so are those at the nodes of each triple in doubt
        while let Some(f) = queue.pop() {
            if !dirty.insert(f) {
                continue;
            }
            for ri in gp.rules.clone() {
                let key = (ri as u32, f);
                let Some(old) = self.kept.groups[gi].outputs.get(&key) else {
                    continue;
                };
                let old = old.clone();
                for t in old.iter() {
                    if !doubt.contains(t) && !(self.in_base(t)? || self.kept.owned_by(t, lower)) {
                        doubt.insert(*t);
                        queue.extend(endpoints(t));
                    }
                }
                self.replace(gi, key, Vec::new(), &mut |_, t, before| {
                    changed.entry(t).or_insert(before);
                });
            }
        }
        // the triples in doubt that a rule still infers at a node whose edges did not
        // change hold again
        doubt.retain(|t| !self.kept.owned_by(t, bit));
        // insert: evaluate at every node whose edges changed, until nothing does
        let mut pending: FxHashSet<u64> = dirty;
        pending.extend(ins.iter().flat_map(endpoints));
        let mut rounds = 0usize;
        while !pending.is_empty() {
            if rounds == self.cfg.max_rounds {
                return Ok(Err(Fallback(format!(
                    "the maintained rules of order {} passed {} rounds",
                    self.rules[gp.rules.start].key().1,
                    self.cfg.max_rounds
                ))));
            }
            rounds += 1;
            let mut focus: Vec<u64> = pending.drain().collect();
            focus.sort_unstable();
            let visible = |k: &Kept, t: &[u64; 3]| -> bool {
                k.owned_by(t, lower) || (k.owned_by(t, bit) && !doubt.contains(t))
            };
            let mut outs = match self.eval(interner, gp, &focus, &visible)? {
                Ok(o) => o,
                Err(f) => return Ok(Err(f)),
            };
            let mut moved: Vec<[u64; 3]> = Vec::new();
            for ri in gp.rules.clone() {
                for &f in &focus {
                    let new = outs.remove(&(ri as u32, f)).unwrap_or_default();
                    self.replace(gi, (ri as u32, f), new, &mut |_, t, before| {
                        changed.entry(t).or_insert(before);
                        moved.push(t);
                    });
                }
            }
            for t in moved {
                // a triple in doubt that is inferred again holds again; a triple whose
                // presence changed changes the edges of its nodes
                doubt.remove(&t);
                if !(self.in_base(&t)? || self.kept.owned_by(&t, lower)) {
                    pending.extend(endpoints(&t));
                }
            }
        }
        changed.retain(|t, before| *before != self.kept.owned_by(t, bit));
        Ok(Ok((changed, rounds)))
    }
}

#[cfg(test)]
#[path = "shacl_af_tests.rs"]
mod tests;

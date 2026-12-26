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
//! Maintenance keeps outputs per order group. Focus-local groups use counts and
//! backward deletion. Other groups replay their rounds from the new lower orders,
//! publishing only their net difference. Program edits and collisions with generated
//! blank nodes invalidate all orders and rebuild their ownership in the same pass.

use crate::budget::{Budget, Held, WorkingWarnings, table_bytes, table_grown};
use crate::contract::FallbackReason;
use crate::terms::Terms;
use crate::{Derivation, InferredLimitExceeded, ReasonOptions, facts, graph, progress};
use anyhow::{Context as _, Result, bail};
use oxrdf::Term;
use rustc_hash::{FxHashMap, FxHashSet};
use sparkles_budget::sizes::vec_grown;
use sparkles_core::id::Id;
use sparkles_core::sparql::ctx::DEFAULT_GRAPH_IRI;
use sparkles_core::store::{Snapshot, WriteTxn, parse_bnode_label};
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
    /// every blank node the rules made, which an input triple must not name for a
    /// maintained run to stay a run in full up to the names of blank nodes
    generated: FxHashSet<u64>,
    /// the bytes of the keys of `blanks` besides the table
    blank_bytes: usize,
}

/// The bytes of a key of [`Interner::blanks`] besides its table entry.
fn blank_key_bytes(label: &str, solution: &[Option<u64>]) -> usize {
    label.len() + std::mem::size_of_val(solution)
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
                            self.generated.insert(id.0);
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
                        self.blank_bytes += blank_key_bytes(&k.1, &k.2);
                        self.blanks.insert(k, id);
                        self.generated.insert(id.0);
                        id.0
                    }
                }
            }
        })
    }
}

/// What a run reads besides the data: the shapes and the analysis of their rules.
#[derive(Clone)]
struct Program {
    shapes: Arc<Shapes>,
    plan: Arc<Plan>,
    /// the IRIs of the input graphs
    iris: Vec<String>,
    /// the ids of the nodes that describe the shapes, when the shapes are read from the
    /// input graphs
    schema_nodes: FxHashSet<u64>,
    /// the ids of the properties declared subproperties of `spin:rule`, used or not, when
    /// the shapes are read from the input graphs
    rule_properties: FxHashSet<u64>,
    /// the heap the parsed shapes, the plan and the IRIs hold, estimated when read
    shapes_bytes: usize,
}

impl Program {
    /// The heap the program holds.
    fn heap_bytes(&self) -> usize {
        self.shapes_bytes
            + table_bytes(self.schema_nodes.capacity(), size_of::<u64>())
            + table_bytes(self.rule_properties.capacity(), size_of::<u64>())
    }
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
    let plan = Plan::new(&shapes, rules, cfg, schema.spin, &iris);
    let (schema_nodes, rule_properties) = if cfg.shapes.is_empty() {
        let ids = schema
            .nodes
            .iter()
            .filter_map(|t| snap.lookup_term(t).map(|id| id.0))
            .collect();
        // a declared property is a term of the store, so every one has an id
        let props = schema
            .rule_properties
            .iter()
            .filter_map(|p| snap.lookup_term(&Term::NamedNode(p.clone())).map(|id| id.0))
            .collect();
        (ids, props)
    } else {
        (FxHashSet::default(), FxHashSet::default())
    };
    let shapes_bytes = shapes.heap_bytes()
        + plan.groups.capacity() * size_of::<GroupPlan>()
        + plan.reason.as_ref().map_or(0, String::capacity)
        + iris
            .iter()
            .map(|i| i.capacity() + size_of::<String>())
            .sum::<usize>();
    Ok(Program {
        shapes: Arc::new(shapes),
        plan: Arc::new(plan),
        iris,
        schema_nodes,
        rule_properties,
        shapes_bytes,
    })
}

/// The isolated parity run needs the same named graphs as the original
/// SPARQL evaluation. Copy them without adding them to the default union.
pub(crate) fn parity_graphs(
    snap: &Snapshot,
    cfg: &ShaclAf,
    inputs: &[Id],
    graphs: &mut Vec<Id>,
    held: &mut Held,
) -> Result<()> {
    use crate::incremental::push_charged;
    use spargebra::{Query, algebra::GraphPattern, term::NamedNodePattern};
    use sparkles_core::sparql::{ctx::UNION_GRAPH_IRI, visit_graph_patterns};
    let program = program(snap, cfg, inputs)?;
    let _program_held = Held::try_new(held.budget(), program.heap_bytes())?;
    let mut all_named = false;
    let mut add = |iri: Option<&str>| -> Result<()> {
        let id = match iri {
            None | Some(UNION_GRAPH_IRI) => {
                all_named = true;
                return Ok(());
            }
            Some(DEFAULT_GRAPH_IRI) => Some(Id::DEFAULT_GRAPH),
            Some(name) => snap.lookup_iri_controlled(name, &mut |_| Ok(()), &mut || Ok(()))?,
        };
        if let Some(id) = id {
            push_charged(graphs, id, held)?;
        }
        Ok(())
    };
    for name in &cfg.shapes {
        add(Some(name))?;
    }
    program.shapes.visit_rule_queries(|q| {
        if let Some(d) = q.dataset() {
            for name in d.default.iter().chain(d.named.iter().flatten()) {
                add(Some(name.as_str()))?;
            }
        }
        let pattern = match q {
            Query::Select { pattern, .. }
            | Query::Construct { pattern, .. }
            | Query::Ask { pattern, .. }
            | Query::Describe { pattern, .. } => pattern,
        };
        visit_graph_patterns(pattern, |gp| {
            if let GraphPattern::Graph { name, .. } = gp {
                add(match name {
                    NamedNodePattern::NamedNode(n) => Some(n.as_str()),
                    NamedNodePattern::Variable(_) => None,
                })?;
            }
            Ok(())
        })
    })?;
    if all_named {
        for id in snap.graph_ids()? {
            push_charged(graphs, id, held)?;
        }
    }
    Ok(())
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
    let budget = Budget::for_run(opts.max_memory, opts.memory_parent.clone());
    derive_for_cache(txn, snap, cfg, graphs, opts, budget, keep).map(|(d, g, k, _)| (d, g, k))
}

/// A full run: its derivation and groups, what it keeps for a maintained run, and why
/// the rules cannot be maintained.
pub(crate) type Derived = (Derivation, Vec<RuleGroup>, Option<Kept>, Option<String>);

/// Derive the closure of the `shacl-af` rules over the input graphs `graphs` of `snap`,
/// the state `txn` holds. When `keep` is set, keep what a maintained run of the rules
/// starts from if the rules can be maintained ([`Plan::reason`]), and return why not
/// otherwise. The run is charged to `budget`.
pub(crate) fn derive_for_cache(
    txn: &mut WriteTxn<'_>,
    snap: Arc<Snapshot>,
    cfg: &ShaclAf,
    graphs: &[Id],
    opts: &ReasonOptions,
    budget: Arc<Budget>,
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
        generated: FxHashSet::default(),
        blank_bytes: 0,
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
    // the charge of the state of every group that ended, which the run keeps
    let mut kept_held = Held::new(&budget);
    let mut kept_bytes = 0usize;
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
        // Non-monotone groups can lose solutions in later rounds. Their
        // conclusions, like the overlay, are the union of all rounds.
        let replay = keep && program.plan.groups[kept_groups.len()].replay;
        let mut union = FxHashSet::default();
        let mut last: Outputs = FxHashMap::default();
        let mut last_held = Held::new(&budget);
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
                        if replay {
                            if crate::incremental::insert_set_charged(
                                &mut union,
                                (ri, f.0, t),
                                &mut last_held,
                            )? {
                                last_held.try_grow(OUTPUT_BYTES)?;
                                last.entry((ri as u32, f.0)).or_default().push(t);
                            }
                        } else if keep {
                            outs_held.try_grow(OUTPUT_BYTES)?;
                            outs.entry((ri as u32, f.0)).or_default().push(t);
                        }
                        if !found.contains(&t) && !g.try_contains(&t)? {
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
            if keep && !replay {
                last = outs;
                last_held = outs_held;
            }
            if added == 0 || cfg.one_pass {
                break;
            }
        }
        if keep {
            // the group's state is admitted beside the outputs it is built from, and
            // then charged at its size
            kept_held.try_grow(GroupState::estimate(&last))?;
            let st = GroupState::from_outputs(last);
            drop(last_held);
            kept_bytes += st.heap_bytes();
            kept_held.try_set(kept_bytes)?;
            kept_groups.push(st);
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
        let Interner {
            blanks,
            generated,
            blank_bytes,
            ..
        } = interner;
        // the indexes of the inferred triples are admitted as they are built
        let mut k = Kept::new(
            base_snap,
            sub_class_of_id(&snap),
            cfg.clone(),
            graphs.to_vec(),
            program,
            kept_groups,
            blanks,
            blank_bytes,
            generated,
            &base,
            &mut kept_held,
        )?;
        // the state stays charged to the run until the cache admits it
        kept_held.try_set(k.heap_bytes())?;
        k.held = Some(kept_held);
        Some(k)
    } else {
        drop(kept_held);
        None
    };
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
        relation_part: None,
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
    spin: bool,
    /// some rule reads the class hierarchy
    classes: bool,
}

#[derive(Debug)]
struct GroupPlan {
    rules: std::ops::Range<usize>,
    /// the group's rules read what they infer, so the group is evaluated to its fixed
    /// point; otherwise once, over what the earlier groups left
    recursive: bool,
    replay: bool,
}

/// The most groups a maintained run keeps apart.
const MAX_MAINTAINED_GROUPS: usize = 64;

impl Plan {
    fn new(
        shapes: &Shapes,
        rules: &[sparkles_shacl::rules::Rule],
        cfg: &ShaclAf,
        spin: bool,
        inputs: &[String],
    ) -> Plan {
        let mut plan = Plan {
            groups: Vec::new(),
            reason: shapes.rule_replay_blocker(inputs),
            classes: false,
            spin,
        };
        let mut at = 0usize;
        while at < rules.len() {
            let key = rules[at].key();
            let end = at + rules[at..].iter().take_while(|r| r.key() == key).count();
            let mut ms = Vec::new();
            let mut replay = spin;
            for r in &rules[at..end] {
                match r.maintenance(shapes) {
                    Ok(m) => ms.push(m),
                    Err(_) => replay = true,
                }
            }
            let classes = ms.iter().any(|m| m.classes);
            plan.classes |= classes;
            let feeds = !cfg.one_pass
                && ms
                    .iter()
                    .any(|w| ms.iter().any(|r| Maintenance::feeds(w, r)));
            replay |=
                !cfg.one_pass && classes && ms.iter().any(Maintenance::writes_class_hierarchy);
            replay |= feeds && ms.iter().any(|m| !m.monotone);
            plan.groups.push(GroupPlan {
                rules: at..end,
                recursive: feeds,
                replay,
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
#[derive(Clone, Default)]
struct GroupState {
    /// the triples each rule (by its index) infers at each focus node, sorted
    outputs: FxHashMap<(u32, u64), Box<[[u64; 3]]>>,
    /// the number of rules and focus nodes that infer each triple
    counts: FxHashMap<[u64; 3], u32>,
    /// the bytes of the slices of `outputs`
    output_bytes: usize,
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
            st.output_bytes += v.len() * size_of::<[u64; 3]>();
            st.outputs.insert(k, v.into_boxed_slice());
        }
        st
    }

    /// The most heap the state of `outs` holds once built.
    fn estimate(outs: &Outputs) -> usize {
        let n: usize = outs.values().map(Vec::len).sum();
        table_bytes(outs.len(), size_of::<((u32, u64), Box<[[u64; 3]]>)>())
            + n * size_of::<[u64; 3]>()
            + table_bytes(n, size_of::<([u64; 3], u32)>())
    }

    /// The heap the state holds, by the capacities of its tables.
    fn heap_bytes(&self) -> usize {
        table_bytes(
            self.outputs.capacity(),
            size_of::<((u32, u64), Box<[[u64; 3]]>)>(),
        ) + table_bytes(self.counts.capacity(), size_of::<([u64; 3], u32)>())
            + self.output_bytes
    }
}

/// What a `shacl-af` run keeps for the next run to maintain: the inferences of each rule
/// at each focus node, grouped as the rules run, and the blank nodes the rules made.
pub(crate) struct Kept {
    /// the snapshot the inferences are of, whose input graphs the next run compares
    pub(crate) snap: Arc<Snapshot>,
    pub(crate) cfg: ShaclAf,
    pub(crate) graphs: Vec<Id>,
    /// the shapes and their analysis, which a copy of the state shares
    program: Arc<Program>,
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
    /// the inferred triples whose presence a maintained run changed, with whether the
    /// rules inferred each before the run, while it runs
    changed: Option<FxHashMap<[u64; 3], bool>>,
    /// every blank node the rules made
    generated: FxHashSet<u64>,
    /// the inferred triples that the input graphs do not hold
    derived: usize,
    /// the bytes of the vectors of `adj`
    adj_bytes: usize,
    /// the bytes of the keys of `blanks` besides the table
    blank_bytes: usize,
    /// the charge of the state to the run that made it, until the cache admits it
    pub(crate) held: Option<Held>,
}

impl std::fmt::Debug for Kept {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Kept")
            .field("commit", &self.snap.commit)
            .field("cfg", &self.cfg)
            .field("graphs", &self.graphs)
            .field("inferred", &self.owners.len())
            .field("derived", &self.derived)
            .finish_non_exhaustive()
    }
}

impl Kept {
    /// The state of a full run's groups, whose indexes are admitted to `held` before
    /// they grow: the table of owners as each distinct triple arrives, and the other
    /// indexes once the number of distinct triples is known.
    #[allow(clippy::too_many_arguments)]
    fn new(
        snap: Arc<Snapshot>,
        sub_class_of: Option<u64>,
        cfg: ShaclAf,
        graphs: Vec<Id>,
        program: Program,
        groups: Vec<GroupState>,
        blanks: FxHashMap<(usize, String, Vec<Option<u64>>), Id>,
        blank_bytes: usize,
        generated: FxHashSet<u64>,
        base: &facts::Base,
        held: &mut Held,
    ) -> Result<Kept> {
        const OWNER: usize = size_of::<([u64; 3], u64)>();
        // the groups often infer the same triples, so the table of owners is made for the
        // largest group, which it holds at least, and grows as distinct triples arrive,
        // with the table it grows from held beside the new one
        let first = groups.iter().map(|g| g.counts.len()).max().unwrap_or(0);
        held.try_grow(table_bytes(crate::budget::table_capacity(first), OWNER))?;
        let mut owners: FxHashMap<[u64; 3], u64> =
            FxHashMap::with_capacity_and_hasher(first, Default::default());
        for (i, g) in groups.iter().enumerate() {
            for t in g.counts.keys() {
                let grown = if owners.contains_key(t) {
                    crate::Resized::NONE
                } else {
                    crate::room_for_key(held, owners.capacity(), owners.len(), OWNER)?
                };
                *owners.entry(*t).or_insert(0) |= 1 << i;
                grown.release(held);
            }
        }
        // the indexes by node and of the subclass triples, for the distinct triples
        held.try_grow(Kept::index_estimate(owners.len()))?;
        let mut k = Kept {
            snap,
            cfg,
            graphs,
            program: Arc::new(program),
            groups,
            blanks,
            owners: FxHashMap::default(),
            adj: FxHashMap::default(),
            sub_class_of,
            subclass: FxHashSet::default(),
            changed: None,
            generated,
            derived: 0,
            adj_bytes: 0,
            blank_bytes,
            held: None,
        };
        let mut derived = 0;
        for t in owners.keys() {
            if Some(t[1]) == k.sub_class_of {
                k.subclass.insert(*t);
            }
            k.adj_push(t[0], *t);
            if t[2] != t[0] {
                k.adj_push(t[2], *t);
            }
            if !base.contains(t)? {
                derived += 1;
            }
        }
        k.owners = owners;
        k.derived = derived;
        Ok(k)
    }

    /// The most heap the indexes of `n` distinct inferred triples hold beside their table
    /// of owners while [`Kept::new`] builds them: the table of nodes and the set of
    /// subclass triples, each with the table it grows from, and the vectors of the nodes.
    /// A node of `d` triples holds a vector of at most `max(4, 2d)` slots, with the one it
    /// grew from, which is at most `4d`, so the vectors hold at most 4 slots for each end
    /// of a triple, 8 for a triple whose ends differ.
    fn index_estimate(n: usize) -> usize {
        let triple = size_of::<[u64; 3]>();
        let grown = |items: usize, elem: usize| {
            let b = table_bytes(crate::budget::table_capacity(items), elem);
            b + b / 2
        };
        grown(2 * n, size_of::<(u64, Vec<[u64; 3]>)>()) + 8 * n * triple + grown(n, triple)
    }

    /// The heap a [`Kept::duplicate`] of the state allocates: the state without the
    /// shapes, which the copy shares. A cloned table keeps the capacity of the original
    /// and a cloned vector's capacity is its length, so this is at least the copy's.
    pub(crate) fn copy_bytes(&self) -> usize {
        self.heap_bytes() - self.program.heap_bytes()
    }

    /// A copy of the state, without its charge, for a run that must leave the state as
    /// it was until its commit. The caller admits [`Kept::copy_bytes`] before it makes
    /// the copy, and the copy is charged to the run that maintains it.
    pub(crate) fn duplicate(&self) -> Result<Kept> {
        Ok(Kept {
            snap: self.snap.clone(),
            cfg: self.cfg.clone(),
            graphs: self.graphs.clone(),
            program: self.program.clone(),
            groups: self.groups.clone(),
            blanks: self.blanks.clone(),
            owners: self.owners.clone(),
            adj: self.adj.clone(),
            sub_class_of: self.sub_class_of,
            subclass: self.subclass.clone(),
            changed: None,
            generated: self.generated.clone(),
            derived: self.derived,
            // a cloned vector's capacity is its length
            adj_bytes: self
                .adj
                .values()
                .map(|v| v.len() * size_of::<[u64; 3]>())
                .sum(),
            blank_bytes: self.blank_bytes,
            held: None,
        })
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

    /// The inferred triples whose presence the last maintained run changed, with whether
    /// the rules inferred each before the run: those it added or removed, and some it
    /// removed and added again.
    pub(crate) fn take_changed(&mut self) -> FxHashMap<[u64; 3], bool> {
        self.changed.take().unwrap_or_default()
    }

    /// [`Kept::take_changed`], with the charge of the table moved out of the state's
    /// charge, so that the table stays charged while the caller holds it.
    pub(crate) fn take_changed_charged(&mut self) -> (FxHashMap<[u64; 3], bool>, Option<Held>) {
        let changed = self.take_changed();
        let bytes = table_bytes(changed.capacity(), CHANGE);
        let held = self.held.as_mut().map(|h| h.split(bytes));
        (changed, held)
    }

    /// The heap the state holds, by the capacities of its tables and the sizes the state
    /// keeps of its vectors, with the parsed shapes, the blank nodes the rules made, the
    /// changes of a maintained run while it runs, and the names of the shapes graphs and
    /// the input graphs.
    /// It takes a step per group of rules, not per inferred triple.
    pub(crate) fn heap_bytes(&self) -> usize {
        let triple = size_of::<[u64; 3]>();
        let mut n = table_bytes(self.owners.capacity(), size_of::<([u64; 3], u64)>())
            + table_bytes(self.subclass.capacity(), triple)
            + table_bytes(self.adj.capacity(), size_of::<(u64, Vec<[u64; 3]>)>())
            + table_bytes(
                self.blanks.capacity(),
                size_of::<((usize, String, Vec<Option<u64>>), Id)>(),
            )
            + table_bytes(self.generated.capacity(), size_of::<u64>())
            + self.groups.capacity() * size_of::<GroupState>()
            + self.changed.as_ref().map_or(0, |c| {
                table_bytes(c.capacity(), size_of::<([u64; 3], bool)>())
            })
            + self.graphs.capacity() * size_of::<Id>()
            + self.cfg.shapes.capacity() * size_of::<String>()
            + self.cfg.shapes.iter().map(String::capacity).sum::<usize>()
            + self.adj_bytes
            + self.blank_bytes
            + self.program.heap_bytes();
        for g in &self.groups {
            n += g.heap_bytes();
        }
        n
    }

    /// Push `t` on the inferred triples of node `n`.
    fn adj_push(&mut self, n: u64, t: [u64; 3]) {
        let v = self.adj.entry(n).or_default();
        let before = v.capacity();
        v.push(t);
        self.adj_bytes += (v.capacity() - before) * size_of::<[u64; 3]>();
    }

    /// Record that group `gi` infers `t`.
    fn own(&mut self, t: [u64; 3], gi: usize) {
        let e = self.owners.entry(t).or_insert(0);
        let new = *e == 0;
        *e |= 1 << gi;
        if new {
            if let Some(c) = self.changed.as_mut() {
                c.entry(t).or_insert(false);
            }
            if Some(t[1]) == self.sub_class_of {
                self.subclass.insert(t);
            }
            self.adj_push(t[0], t);
            if t[2] != t[0] {
                self.adj_push(t[2], t);
            }
        }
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
            c.entry(t).or_insert(true);
        }
        self.owners.remove(&t);
        self.subclass.remove(&t);
        for n in [t[0], t[2]] {
            if let Some(v) = self.adj.get_mut(&n) {
                if let Some(i) = v.iter().position(|x| *x == t) {
                    v.swap_remove(i);
                }
                if v.is_empty() {
                    self.adj_bytes -= v.capacity() * size_of::<[u64; 3]>();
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

/// Why a maintained run gave way to a full run: its words, and the reason of the
/// contract when it is not one the words name.
#[derive(Debug)]
pub(crate) struct Fallback(pub(crate) String, pub(crate) Option<FallbackReason>);

const OPTIONS_CHANGED: &str = "the profile's options changed";
const GRAPHS_CHANGED: &str = "the input graphs changed";
const STORE_REWRITTEN: &str = "the store was rewritten since the previous run";

impl Fallback {
    fn text(m: impl Into<String>) -> Fallback {
        Fallback(m.into(), None)
    }

    fn typed(r: FallbackReason) -> Fallback {
        Fallback(r.to_string(), Some(r))
    }

    /// The reason of the contract: a change of the options or the shapes is a change of
    /// the program, and the other reasons keep their words.
    pub(crate) fn reason(self) -> FallbackReason {
        if let Some(r) = self.1 {
            return r;
        }
        match self.0.as_str() {
            OPTIONS_CHANGED => FallbackReason::ProgramChanged,
            GRAPHS_CHANGED => FallbackReason::InputsChanged,
            _ => FallbackReason::Other(self.0),
        }
    }
}

/// The result of a maintained run.
pub(crate) type Maintained = (Derivation, Vec<RuleGroup>, Kept, DeletionWork);

/// Memory a caller admitted to a maintained run before it handed the run its state, such
/// as a copy of a kept state: the run's budget and the charge, which the run takes over
/// as the charge of the state.
pub(crate) struct Admitted {
    pub(crate) budget: Arc<Budget>,
    pub(crate) held: Held,
}

/// The changes of the union of the input graphs since the kept state, as triples.
#[derive(Default, Debug)]
pub(crate) struct BaseChanges {
    pub(crate) reset: bool,
    pub(crate) added: Vec<[u64; 3]>,
    pub(crate) removed: Vec<[u64; 3]>,
}

/// The bounds of the deletions of a maintained run ([`crate::contract::DerivationLimits`]):
/// the nodes and inferences the deletions of the groups that read what they infer may
/// visit, and the scratch memory they may hold. `None` takes the default: four visits
/// per inferred triple with a floor of 2^20, and the state's heap with a floor of 64 MiB.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct DeletionBounds {
    pub(crate) visits: Option<u64>,
    pub(crate) held_bytes: Option<usize>,
}

/// The work of the deletions of a maintained run, with their bounds when a group that
/// reads what it infers ran.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct DeletionWork {
    pub(crate) visits: u64,
    pub(crate) visit_limit: Option<u64>,
    pub(crate) peak_held_bytes: u64,
    pub(crate) held_limit_bytes: Option<u64>,
}

/// Whether `kept` can be maintained over `snap`, whose input graphs differ from those of
/// `kept.snap` by `changes`, before the run changes it: the options, the input graphs,
/// the store's generation, the rules, the shapes, the class hierarchy that rules read
/// and the blank nodes the rules made. The scratch of the check is charged to `budget`,
/// which holds the resolved changes, so that both are admitted against one limit.
/// `Some` says why the run must be a full one.
pub(crate) fn check(
    kept: &Kept,
    snap: &Snapshot,
    cfg: &ShaclAf,
    graphs: &[Id],
    changes: &mut BaseChanges,
    opts: &ReasonOptions,
    budget: &Arc<Budget>,
) -> Result<Option<Fallback>> {
    let fallback = |m: &str| Ok(Some(Fallback::text(m)));
    if &kept.cfg != cfg {
        return fallback(OPTIONS_CHANGED);
    }
    if kept.graphs != graphs {
        return fallback(GRAPHS_CHANGED);
    }
    if !Arc::ptr_eq(&kept.snap.generation, &snap.generation) {
        return fallback(STORE_REWRITTEN);
    }
    if let Some(r) = &kept.program.plan.reason {
        return fallback(r.as_str());
    }
    changes.reset |= needs_reset(kept, snap, cfg, changes, opts, budget)?;
    Ok(None)
}

fn needs_reset(
    kept: &Kept,
    snap: &Snapshot,
    cfg: &ShaclAf,
    changes: &BaseChanges,
    opts: &ReasonOptions,
    budget: &Arc<Budget>,
) -> Result<bool> {
    let check = || {
        if opts
            .cancel
            .as_ref()
            .is_some_and(|c| c.load(Ordering::Relaxed))
        {
            bail!("reasoning cancelled");
        }
        budget.check()?;
        Ok(())
    };
    check()?;
    // The two snapshots share their generation. Compare the persistent deltas
    // directly, including graphs that were absent when the program was read.
    if !cfg.shapes.is_empty() {
        let mut ids = FxHashSet::default();
        let mut held = Held::new(budget);
        for name in &cfg.shapes {
            check()?;
            if let Some(id) = sparkles_core::validation::graph_id(snap, name)
                .or_else(|| sparkles_core::validation::graph_id(&kept.snap, name))
            {
                crate::incremental::insert_set_charged(&mut ids, id, &mut held)?;
            }
        }
        let clean = snap.delta.changes_since(&kept.snap.delta, |q| {
            !ids.contains(&q[3])
                && !opts
                    .cancel
                    .as_ref()
                    .is_some_and(|c| c.load(Ordering::Relaxed))
        });
        check()?;
        if !clean {
            return Ok(true);
        }
    }
    let all = {
        let mut s = snap.clone();
        s.dvocab_len = u64::MAX;
        s
    };
    let changed = || changes.added.iter().chain(&changes.removed);
    if cfg.shapes.is_empty() {
        for t in changed() {
            check()?;
            // a triple with a subproperty of `spin:rule` attaches a SPIN rule, even when
            // the property had no use when the shapes were read
            if kept.program.schema_nodes.contains(&t[0])
                || kept.program.rule_properties.contains(&t[1])
            {
                return Ok(true);
            }
            // the predicate decides first: only an `rdf:type` triple reads its object,
            // and only an IRI object can make it schema, so that a large literal or
            // triple term an added data triple holds is never decoded here
            let Some(Term::NamedNode(p)) = all.term(Id(t[1])) else {
                bail!("invalid SHACL change predicate");
            };
            let schema = if p.as_str() == oxrdf::vocab::rdf::TYPE.as_str() {
                matches!(all.term_kind(Id(t[2])), sparkles_core::store::TermKind::Iri)
                    && matches!(all.term(Id(t[2])), Some(Term::NamedNode(o))
                        if RuleSchema::schema_class(o.as_str()))
            } else {
                RuleSchema::schema_predicate(p.as_str())
            };
            if schema {
                return Ok(true);
            }
        }
    }
    if kept.program.plan.spin {
        // Translation resolves inherited template bodies and checks typed
        // arguments, including types supplied in a separate data graph.
        let ty = all.lookup_iri_controlled(
            oxrdf::vocab::rdf::TYPE.as_str(),
            &mut |_| Ok(()),
            &mut || Ok(()),
        )?;
        let sub = all.lookup_iri_controlled(
            oxrdf::vocab::rdfs::SUB_CLASS_OF.as_str(),
            &mut |_| Ok(()),
            &mut || Ok(()),
        )?;
        for t in changed() {
            check()?;
            if [ty, sub].contains(&Some(Id(t[1]))) {
                return Ok(true);
            }
        }
    }
    // a full run names the blank nodes of its rules afresh, so that an input triple that
    // names one the rules made here is about a node a full run does not make
    if changes
        .added
        .iter()
        .any(|t| kept.generated.contains(&t[0]) || kept.generated.contains(&t[2]))
    {
        return Ok(true);
    }
    // and so is an input triple that names one inside an RDF 1.2 triple term, at any
    // depth, which the stored key of the triple term says without decoding it
    if !kept.generated.is_empty() {
        for t in &changes.added {
            for &n in [t[0], t[2]].iter() {
                if snap.generation.is_triple_term(Id(n))?
                    && triple_names_generated(&all, Id(n), &kept.generated, budget, opts)?
                {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}

/// Whether the stored triple term `id` names a blank node of `generated` as the subject
/// or the object of a triple term at any depth. A key of the base vocabulary is rebuilt
/// with its scratch charged to `budget` and cancellation checked, and every key is
/// walked in place, so that a triple term holding a large literal is never decoded.
fn triple_names_generated(
    snap: &Snapshot,
    id: Id,
    generated: &FxHashSet<u64>,
    budget: &Arc<Budget>,
    opts: &ReasonOptions,
) -> Result<bool> {
    use sparkles_core::id::Tag;
    let cancelled = || -> Result<()> {
        if opts
            .cancel
            .as_ref()
            .is_some_and(|c| c.load(Ordering::Relaxed))
        {
            bail!("reasoning cancelled");
        }
        Ok(())
    };
    match id.tag() {
        Tag::Vocab => {
            let scratch = std::cell::RefCell::new(Held::new(budget));
            Ok(snap
                .generation
                .vocab
                .get_with_controlled_capacity_checked(
                    snap.generation.vocab.rank_or_end(id),
                    |old, new| -> Result<()> {
                        scratch.borrow_mut().try_set(old.saturating_add(new))?;
                        Ok(())
                    },
                    |capacity| -> Result<()> {
                        scratch.borrow_mut().try_set(capacity)?;
                        Ok(())
                    },
                    |_| cancelled(),
                    |key| Ok(key_names_generated(key, generated)),
                )?
                .unwrap_or(false))
        }
        Tag::Delta => Ok(snap.generation.dvocab.with(|v| {
            v.get(id.payload())
                .is_some_and(|key| key_names_generated(key, generated))
        })),
        _ => Ok(false),
    }
}

/// Whether the vocabulary key `key` is a stored blank node of `generated`, or a triple
/// term whose subject or object is one at any depth, read from the key's bytes. A triple
/// term's key is `'(' (varint length, key){3}` and a blank node's `'_'` and its id in 8
/// big-endian bytes, as [`sparkles_core::id::key_to_term`] reads them. A subject that is
/// not a blank node or an IRI, and a malformed key, name no blank node.
fn key_names_generated(mut key: &[u8], generated: &FxHashSet<u64>) -> bool {
    let blank = |k: &[u8]| -> bool {
        let Some(bytes) = k
            .strip_prefix(b"_")
            .and_then(|b| <[u8; 8]>::try_from(b).ok())
        else {
            return false;
        };
        let payload = u64::from_be_bytes(bytes) & sparkles_core::id::PAYLOAD_MASK;
        payload & Id::LOCAL_BNODE_BIT == 0 && generated.contains(&Id::bnode(payload).0)
    };
    // each nested object is shorter than the key that holds it, so the walk ends
    loop {
        if key.first() != Some(&b'(') {
            return blank(key);
        }
        let Some([subject, _, object]) = triple_key_parts(key) else {
            return false;
        };
        if blank(subject) {
            return true;
        }
        key = object;
    }
}

/// The keys of the subject, the predicate and the object of a triple term's key, or
/// `None` when it is malformed.
fn triple_key_parts(key: &[u8]) -> Option<[&[u8]; 3]> {
    let mut pos = 1usize;
    let mut part = || -> Option<&[u8]> {
        let mut len = 0u64;
        let mut shift = 0u32;
        loop {
            let b = *key.get(pos)?;
            pos += 1;
            len |= u64::from(b & 0x7f).checked_shl(shift)?;
            if b < 0x80 {
                break;
            }
            shift += 7;
            if shift >= 64 {
                return None;
            }
        }
        let end = pos.checked_add(usize::try_from(len).ok()?)?;
        let p = key.get(pos..end)?;
        pos = end;
        Some(p)
    };
    let parts = [part()?, part()?, part()?];
    (pos == key.len()).then_some(parts)
}

/// [`check`], then [`maintain_checked`] with the default deletion bounds.
#[cfg(test)]
pub(crate) fn maintain(
    txn: &mut WriteTxn<'_>,
    snap: Arc<Snapshot>,
    kept: Kept,
    cfg: &ShaclAf,
    graphs: &[Id],
    changes: &BaseChanges,
    opts: &ReasonOptions,
) -> Result<std::result::Result<Maintained, Fallback>> {
    maintain_bounded(
        txn,
        snap,
        kept,
        cfg,
        graphs,
        changes,
        opts,
        DeletionBounds::default(),
    )
}

/// [`check`], then [`maintain_checked`].
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn maintain_bounded(
    txn: &mut WriteTxn<'_>,
    snap: Arc<Snapshot>,
    kept: Kept,
    cfg: &ShaclAf,
    graphs: &[Id],
    changes: &BaseChanges,
    opts: &ReasonOptions,
    bounds: DeletionBounds,
) -> Result<std::result::Result<Maintained, Fallback>> {
    let budget = Budget::for_run(opts.max_memory, opts.memory_parent.clone());
    let mut changes = BaseChanges {
        added: changes.added.clone(),
        removed: changes.removed.clone(),
        reset: false,
    };
    if let Some(f) = check(&kept, &snap, cfg, graphs, &mut changes, opts, &budget)? {
        return Ok(Err(f));
    }
    let mut work = DeletionWork::default();
    maintain_checked(
        txn, snap, kept, cfg, graphs, &changes, opts, bounds, None, &mut work,
    )
}

/// Maintain the inferences of `kept`, which [`check`] passed, over `snap`, whose input
/// graphs differ from those of `kept.snap` by `changes`. The rules are evaluated again
/// at the nodes the changes touch: a group that reads what it infers deletes what the
/// removed triples may have supported and derives it again where it still holds (DRed),
/// within `bounds`, and other groups count the rules and focus nodes that infer each
/// triple. The derivation the run returns holds no derived triple: the inferred triples
/// are those `kept` infers and the input graphs do not hold, whose number the run keeps
/// from the triples whose presence changed. `Ok(Err)` says why the run must be a full
/// one, and returns nothing of `kept`, which the caller drops.
///
/// The changes are sorted. `admitted` is memory the caller charged for `kept` before it
/// made it, which the run takes over with its budget. `work` holds the work of the
/// deletions however the run ends, so that a run that falls back reports it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn maintain_checked(
    txn: &mut WriteTxn<'_>,
    snap: Arc<Snapshot>,
    mut kept: Kept,
    cfg: &ShaclAf,
    graphs: &[Id],
    changes: &BaseChanges,
    opts: &ReasonOptions,
    bounds: DeletionBounds,
    admitted: Option<Admitted>,
    work: &mut DeletionWork,
) -> Result<std::result::Result<Maintained, Fallback>> {
    let fallback = |m: String| Ok(Err(Fallback::text(m)));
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
    progress(opts, 0.1, "maintaining the SHACL rules");
    // the state the run updates in place is charged to it while it runs, and after it
    // until the cache admits it
    drop(kept.held.take());
    let (budget, mut kept_held) = match admitted {
        Some(Admitted { budget, mut held }) => {
            held.try_set(kept.heap_bytes())?;
            (budget, held)
        }
        None => {
            let budget = Budget::for_run(opts.max_memory, opts.memory_parent.clone());
            let held = Held::try_new(&budget, kept.heap_bytes())?;
            (budget, held)
        }
    };
    kept.changed = Some(FxHashMap::default());
    if changes.reset {
        // Rule positions and template labels can acquire new meanings. Seed the
        // delta with the old ownership, then readmit only the new derivations.
        let new = program(&snap, cfg, graphs)?;
        if let Some(reason) = &new.plan.reason {
            return Ok(Err(Fallback::typed(FallbackReason::RuleBlocker {
                detail: reason.clone(),
            })));
        }
        kept_held.try_grow(
            new.heap_bytes()
                + table_bytes(crate::budget::table_capacity(kept.owners.len()), CHANGE),
        )?;
        let mut changed =
            FxHashMap::with_capacity_and_hasher(kept.owners.len(), Default::default());
        for &t in kept.owners.keys() {
            if opts
                .cancel
                .as_ref()
                .is_some_and(|c| c.load(Ordering::Relaxed))
            {
                bail!("reasoning cancelled");
            }
            changed.insert(t, true);
        }
        kept.changed = Some(changed);
        kept.groups = vec![GroupState::default(); new.plan.groups.len()];
        kept.program = Arc::new(new);
        kept.owners.clear();
        kept.adj.clear();
        kept.adj_bytes = 0;
        kept.subclass.clear();
        kept.blanks.clear();
        kept.generated.clear();
        kept.blank_bytes = 0;
        kept_held.try_set(kept.heap_bytes())?;
    }
    let classes = kept.program.plan.classes;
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
    let generated = std::mem::take(&mut kept.generated);
    let mut interner = Interner {
        txn,
        blanks,
        labels: FxHashMap::default(),
        generated,
        blank_bytes: kept.blank_bytes,
    };
    let max_visits = bounds
        .visits
        .unwrap_or_else(|| (kept.owners.len() as u64).saturating_mul(4).max(1 << 20));
    let max_held = bounds
        .held_bytes
        .unwrap_or_else(|| kept.heap_bytes().max(64 << 20));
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
        work,
        max_visits,
        max_held,
        kept_held: &mut kept_held,
    };
    debug_assert!(changes.added.is_sorted() && changes.removed.is_sorted());
    // the changes of the state the next group reads: the input graphs and the
    // inferences of the groups so far, charged before they are made
    let mut flow = Held::try_new(
        &budget,
        delta_set_bytes(changes.added.len()) + delta_set_bytes(changes.removed.len()),
    )?;
    let mut ins: FxHashSet<[u64; 3]> = changes.added.iter().copied().collect();
    let mut del: FxHashSet<[u64; 3]> = changes.removed.iter().copied().collect();
    // An earlier order can mask a base change in the union without
    // masking it in a named GRAPH read by a later order.
    let base_changed = !ins.is_empty() || !del.is_empty();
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
        let hierarchy = classes
            && ins
                .iter()
                .chain(&del)
                .any(|t| Some(t[1]) == cx.kept.sub_class_of);
        let r = if changes.reset
            || hierarchy
            || (gp.replay && (base_changed || !ins.is_empty() || !del.is_empty()))
        {
            Ok(cx.replay(&mut interner, gi, gp)?)
        } else if gp.recursive {
            cx.recursive(&mut interner, gi, gp, &ins, &del)?
        } else {
            cx.once(&mut interner, gi, gp, &ins, &del)?
        };
        // the group's table of changes stays charged while the next changes are made
        let (changed, rounds, _changed_held) = match r {
            Ok(r) => r,
            Err(f) => return Ok(Err(f)),
        };
        if cx.kept.sub_class_of.is_none()
            && let Some(p) = sub_class_of_id(&snap)
        {
            cx.kept.sub_class_of = Some(p);
            cx.kept.subclass.extend(
                changed
                    .keys()
                    .filter(|t| t[1] == p && cx.kept.owners.contains_key(*t))
                    .copied(),
            );
        }
        // the state grew or shrank with the group's inferences
        cx.kept_held.try_set(cx.kept.heap_bytes())?;
        // the state after this group: the input graphs, the earlier groups' inferences
        // and this group's
        let lower = (1u64 << gi) - 1;
        let bit = 1u64 << gi;
        // the candidates, and the next changes, which hold at most as many triples, are
        // charged with the sets they replace before they are made
        let n = ins.len() + del.len() + changed.len();
        flow.try_set(
            delta_set_bytes(ins.len())
                + delta_set_bytes(del.len())
                + n * size_of::<[u64; 3]>()
                + 2 * (delta_set_bytes(n) + delta_set_bytes(n) / 2),
        )?;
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
        flow.try_set(delta_set_bytes(ins.len()) + delta_set_bytes(del.len()))?;
        report.push(RuleGroup {
            shape_order: rules[gp.rules.start].key().0,
            order: rules[gp.rules.start].key().1,
            rules: gp.rules.len(),
            rounds,
        });
    }
    let rounds = cx.rounds;
    let work = *cx.work;
    drop((ins, del));
    drop(flow);
    // the number of inferred triples the input graphs do not hold, from the triples
    // whose presence in either changed: the changes of the input graphs are sorted, so
    // each triple is counted once without a table of those seen
    let added = |t: &[u64; 3]| changes.added.binary_search(t).is_ok();
    let removed = |t: &[u64; 3]| changes.removed.binary_search(t).is_ok();
    let mut derived = kept.derived as i64;
    {
        let changed = kept
            .changed
            .as_ref()
            .expect("a maintained run tracks its changes");
        let first = |t: &&[u64; 3]| !changed.contains_key(*t);
        let once = changes
            .added
            .iter()
            .filter(first)
            .chain(changes.removed.iter().filter(first).filter(|t| !added(t)));
        for t in changed.keys().chain(once) {
            let now_base = base.contains(t)?;
            let then_base = if added(t) {
                false
            } else if removed(t) {
                true
            } else {
                now_base
            };
            let now = kept.infers(t);
            let then = changed.get(t).copied().unwrap_or(now);
            derived += i64::from(now && !now_base) - i64::from(then && !then_base);
        }
    }
    kept.derived = usize::try_from(derived).unwrap_or(0);
    if kept.derived > opts.max_inferred {
        return fallback(format!(
            "the rules infer more than {} triples",
            opts.max_inferred
        ));
    }
    let g = graph::Graph::with_base_in(base.clone(), &budget)?;
    let Interner {
        blanks,
        generated,
        blank_bytes,
        ..
    } = interner;
    kept.blanks = blanks;
    kept.generated = generated;
    kept.blank_bytes = blank_bytes;
    kept.snap = base_snap;
    kept_held.try_set(kept.heap_bytes())?;
    kept.held = Some(kept_held);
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
        relation_part: None,
    };
    Ok(Ok((d, report, kept, work)))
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
    /// the work of the deletions so far, which the caller keeps however the run ends
    work: &'k mut DeletionWork,
    /// the most nodes and inferences the deletions visit
    max_visits: u64,
    /// the most scratch memory the deletions hold
    max_held: usize,
    /// the charge of the state the run maintains, the table of its changes included
    kept_held: &'k mut Held,
}

/// The inferred triples a group's run changed, with whether the group inferred each
/// before the run, the rounds it took, and the charge of the table.
type GroupChange = (FxHashMap<[u64; 3], bool>, usize, Held);

/// What [`Maint::replace`] calls with each triple whose presence it changes, and
/// whether the group inferred it before.
type OnChange<'c> = dyn FnMut(&Kept, [u64; 3], bool) -> Result<()> + 'c;

/// The size of an entry of a table of changes.
const CHANGE: usize = size_of::<([u64; 3], bool)>();

/// The most heap a set of `n` triples holds.
fn delta_set_bytes(n: usize) -> usize {
    table_bytes(crate::budget::table_capacity(n), size_of::<[u64; 3]>())
}

/// The capacities of the scratch of a deletion: the queue of nodes, the triples in doubt,
/// the nodes visited and the triples whose presence changed.
#[derive(Clone, Copy, Default)]
struct DeletionScratch {
    queue: usize,
    doubt: usize,
    dirty: usize,
    changed: usize,
}

impl DeletionScratch {
    fn of(
        queue: &Vec<u64>,
        doubt: &FxHashSet<[u64; 3]>,
        dirty: &FxHashSet<u64>,
        changed: &FxHashMap<[u64; 3], bool>,
    ) -> DeletionScratch {
        DeletionScratch {
            queue: queue.capacity(),
            doubt: doubt.capacity(),
            dirty: dirty.capacity(),
            changed: changed.capacity(),
        }
    }

    /// The heap of the scratch.
    fn bytes(&self) -> usize {
        self.queue * size_of::<u64>()
            + table_bytes(self.doubt, size_of::<[u64; 3]>())
            + table_bytes(self.dirty, size_of::<u64>())
            + table_bytes(self.changed, size_of::<([u64; 3], bool)>())
    }

    /// The new buffers of the scratch for capacities a table or vector grows to, with a
    /// capacity of 0 where it does not grow.
    fn grow_to(&self, queue: usize, doubt: usize, dirty: usize, changed: usize) -> DeletionScratch {
        let new = |now: usize, to: usize| if to > now { to } else { 0 };
        DeletionScratch {
            queue: new(self.queue, queue),
            doubt: new(self.doubt, doubt),
            dirty: new(self.dirty, dirty),
            changed: new(self.changed, changed),
        }
    }
}

fn endpoints(t: &[u64; 3]) -> [u64; 2] {
    [t[0], t[2]]
}

impl Maint<'_, '_> {
    fn in_base(&self, t: &[u64; 3]) -> Result<bool> {
        self.base.contains(t)
    }

    /// Count `n` visits of a deletion that holds `held` bytes of scratch, or say why the
    /// run must be a full one when either passes its bound.
    fn deletion_step(&mut self, n: u64, held: usize) -> Option<Fallback> {
        self.work.visits = self.work.visits.saturating_add(n);
        self.work.peak_held_bytes = self.work.peak_held_bytes.max(held as u64);
        if self.work.visits > self.max_visits {
            return Some(Fallback::typed(FallbackReason::VisitBoundExceeded {
                visited: self.work.visits,
                limit: self.max_visits,
                estimated: false,
            }));
        }
        if held > self.max_held {
            return Some(Fallback::typed(FallbackReason::MemoryBoundExceeded {
                held_bytes: held,
                limit_bytes: self.max_held,
            }));
        }
        None
    }

    /// Count `n` visits of a deletion and admit `held` bytes of its scratch, against the
    /// deletion's bound and then the run's budget, before the scratch grows to it.
    fn admit_deletion(
        &mut self,
        scratch: &mut Held,
        n: u64,
        held: usize,
    ) -> Result<Option<Fallback>> {
        if let Some(fb) = self.deletion_step(n, held) {
            return Ok(Some(fb));
        }
        scratch.try_set(held)?;
        Ok(None)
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
            return Ok(Err(Fallback::text(format!(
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

    /// Admit to the state's charge the growth of the run's table of changes that
    /// recording `t` makes, before [`Kept::own`] (`add`) or [`Kept::disown`] for group
    /// `gi` records it.
    fn admit_change(&mut self, t: &[u64; 3], gi: usize, add: bool) -> Result<()> {
        let k = &mut *self.kept;
        let Some(c) = k.changed.as_mut() else {
            return Ok(());
        };
        let records = if add {
            !k.owners.contains_key(t)
        } else {
            k.owners.get(t).is_some_and(|o| o & !(1u64 << gi) == 0)
        };
        if records && !c.contains_key(t) {
            let grown = crate::room_for_key(self.kept_held, c.capacity(), c.len(), CHANGE)?;
            c.reserve(1);
            grown.release(self.kept_held);
        }
        Ok(())
    }

    /// Replace what rule `ri` infers at node `f` with `new`, and call `changed` with each
    /// triple whose count of inferring rules and nodes went from or to 0, before the
    /// change. The growth of the run's table of changes is admitted before it is made.
    fn replace(
        &mut self,
        gi: usize,
        key: (u32, u64),
        new: Vec<[u64; 3]>,
        changed: &mut OnChange<'_>,
    ) -> Result<Box<[[u64; 3]]>> {
        let old = self.kept.groups[gi]
            .outputs
            .remove(&key)
            .unwrap_or_default();
        self.kept.groups[gi].output_bytes -= std::mem::size_of_val(&*old);
        self.kept.groups[gi].output_bytes += std::mem::size_of_val(&*new);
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
                        changed(self.kept, t, true)?;
                        self.admit_change(&t, gi, false)?;
                        self.kept.disown(t, gi);
                    }
                }
                std::cmp::Ordering::Greater => {
                    let t = new[j];
                    j += 1;
                    let c = self.kept.groups[gi].counts.entry(t).or_default();
                    *c += 1;
                    if *c == 1 {
                        changed(self.kept, t, false)?;
                        self.admit_change(&t, gi, true)?;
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
        Ok(old)
    }

    /// Evaluate one order without any of its old support, including facts it
    /// shares with later orders. A round reads only the preceding round's
    /// overlay. Absence tests can fire once and then cease to match.
    fn replay(
        &mut self,
        interner: &mut Interner<'_, '_>,
        gi: usize,
        gp: &GroupPlan,
    ) -> Result<GroupChange> {
        let mut scratch = Held::new(self.budget);
        let lower = (1u64 << gi) - 1;
        let mut visible = FxHashSet::default();
        let mut batch = Vec::new();
        let first = self.first;
        let quad = |[s, p, o]: [u64; 3]| [Id(s), Id(p), Id(o), first];
        let opts = self.opts;
        let check = || {
            if opts
                .cancel
                .as_ref()
                .is_some_and(|c| c.load(Ordering::Relaxed))
            {
                bail!("reasoning cancelled");
            }
            Ok(())
        };
        if lower != 0 {
            for (&t, &owners) in &self.kept.owners {
                check()?;
                if owners & lower != 0 && !self.in_base(&t)? {
                    scratch.try_grow(OVERLAY_FACT_BYTES)?;
                    visible.insert(t);
                    batch.push(quad(t));
                }
            }
        }
        let mut overlay = self.snap.clone();
        let mut outs = Outputs::default();
        let mut union = FxHashSet::default();
        let mut rounds = 0;
        loop {
            check()?;
            if rounds >= self.cfg.max_rounds || self.rounds >= opts.max_iterations {
                bail!(
                    "SHACL rules of order {} did not reach a fixed point within the iteration limit",
                    self.rules[gp.rules.start].key().1
                );
            }
            if !batch.is_empty() {
                sparkles_budget::sort_checked(&mut batch, check)?;
                overlay = Arc::new(overlay.with_overlay(&batch, false)?);
                batch.clear();
            }
            let data = RuleData::new(
                overlay.clone(),
                self.shapes,
                Some(&self.iris[0]),
                &self.iris[1..],
                self.vopts,
            )?;
            let session = data.session(self.shapes)?;
            for ri in gp.rules.clone() {
                let rule = &self.rules[ri];
                session
                    .run_focused(rule, &mut |f, [s, p, o]| {
                        check()?;
                        let t = [
                            interner.id(self.rounds, ri, &s)?,
                            interner.id(self.rounds, ri, &p)?,
                            interner.id(self.rounds, ri, &o)?,
                        ];
                        if !crate::incremental::insert_set_charged(
                            &mut union,
                            (ri, f.0, t),
                            &mut scratch,
                        )? {
                            return Ok(());
                        }
                        scratch.try_grow(OUTPUT_BYTES)?;
                        outs.entry((ri as u32, f.0)).or_default().push(t);
                        if !visible.contains(&t) && !self.in_base(&t)? {
                            if visible.len() >= opts.max_inferred {
                                return Err(InferredLimitExceeded {
                                    limit: opts.max_inferred,
                                    context: " (SHACL rule replay)".into(),
                                }
                                .into());
                            }
                            scratch.try_grow(OVERLAY_FACT_BYTES)?;
                            visible.insert(t);
                            batch.push(quad(t));
                        }
                        Ok(())
                    })
                    .with_context(|| format!("the SHACL rule {}", rule.node))?;
            }
            self.rounds += 1;
            rounds += 1;
            if batch.is_empty() || self.cfg.one_pass {
                break;
            }
        }
        scratch.try_grow(GroupState::estimate(&outs))?;
        let next = GroupState::from_outputs(outs);
        let old = std::mem::replace(&mut self.kept.groups[gi], next);
        let mut held = Held::new(self.budget);
        let mut changed = FxHashMap::default();
        for (source, other, before) in [
            (&old, &self.kept.groups[gi], true),
            (&self.kept.groups[gi], &old, false),
        ] {
            for t in source.counts.keys() {
                check()?;
                if !other.counts.contains_key(t) {
                    let grown =
                        crate::room_for_key(&mut held, changed.capacity(), changed.len(), CHANGE)?;
                    changed.insert(*t, before);
                    grown.release(&mut held);
                }
            }
        }
        // The first use of the hierarchy predicate may be a rule head.
        if self.kept.sub_class_of.is_none() {
            self.kept.sub_class_of = sub_class_of_id(self.snap);
        }
        scratch.try_grow(Kept::index_estimate(changed.len()))?;
        for (&t, &before) in &changed {
            check()?;
            self.admit_change(&t, gi, !before)?;
            if before {
                self.kept.disown(t, gi);
            } else {
                self.kept.own(t, gi);
            }
        }
        Ok((changed, rounds, held))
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
        // the table of the group's changes, admitted as it grows
        let mut changed_held = Held::new(self.budget);
        let mut focus: Vec<u64> = ins.iter().chain(del).flat_map(endpoints).collect();
        focus.sort_unstable();
        focus.dedup();
        if focus.is_empty() {
            return Ok(Ok((changed, 0, changed_held)));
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
                    let grown = if changed.contains_key(&t) {
                        crate::Resized::NONE
                    } else {
                        crate::room_for_key(
                            &mut changed_held,
                            changed.capacity(),
                            changed.len(),
                            CHANGE,
                        )?
                    };
                    changed.entry(t).or_insert(before);
                    grown.release(&mut changed_held);
                    Ok(())
                })?;
            }
        }
        changed.retain(|t, before| *before != self.kept.owned_by(t, 1 << gi));
        Ok(Ok((changed, 1, changed_held)))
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
        self.work.visit_limit = Some(self.max_visits);
        self.work.held_limit_bytes = Some(self.max_held as u64);
        // the scratch of the deletion, charged to the run as well as bounded. Each growth
        // is admitted against both before it is made, with the old and the new buffer of
        // a growing table or vector held at once.
        let mut scratch = Held::new(self.budget);
        let mut sizes = DeletionScratch::default();
        // the removed triples push their nodes, and those the group infers go in doubt
        let owned = del.iter().filter(|t| self.kept.owned_by(t, bit)).count();
        let grown = sizes.grow_to(2 * del.len(), table_grown(0, 0, owned), 0, 0);
        if let Some(fb) = self.admit_deletion(&mut scratch, 0, grown.bytes())? {
            return Ok(Err(fb));
        }
        queue.reserve_exact(2 * del.len());
        doubt.reserve(owned);
        sizes = DeletionScratch::of(&queue, &doubt, &dirty, &changed);
        for t in del {
            queue.extend(endpoints(t));
            if self.kept.owned_by(t, bit) {
                doubt.insert(*t);
            }
        }
        // delete: every inference at a node whose edges lost a triple is in doubt, and
        // so are those at the nodes of each triple in doubt
        while let Some(f) = queue.pop() {
            let grown = sizes.grow_to(0, 0, table_grown(dirty.capacity(), dirty.len(), 1), 0);
            if let Some(fb) = self.admit_deletion(&mut scratch, 1, sizes.bytes() + grown.bytes())? {
                return Ok(Err(fb));
            }
            if !dirty.insert(f) {
                continue;
            }
            sizes = DeletionScratch::of(&queue, &doubt, &dirty, &changed);
            for ri in gp.rules.clone() {
                let key = (ri as u32, f);
                let Some(n) = self.kept.groups[gi].outputs.get(&key).map(|o| o.len()) else {
                    continue;
                };
                // the inferences at the node, each of which may go in doubt, push its
                // nodes and change its presence
                let grown = sizes.grow_to(
                    vec_grown(queue.capacity(), queue.len(), 2 * n, size_of::<u64>()),
                    table_grown(doubt.capacity(), doubt.len(), n),
                    0,
                    table_grown(changed.capacity(), changed.len(), n),
                );
                if let Some(fb) =
                    self.admit_deletion(&mut scratch, n as u64, sizes.bytes() + grown.bytes())?
                {
                    return Ok(Err(fb));
                }
                queue.reserve(2 * n);
                doubt.reserve(n);
                changed.reserve(n);
                sizes = DeletionScratch::of(&queue, &doubt, &dirty, &changed);
                // the group's table of changes was admitted with the scratch above, and
                // the run's is admitted to the state's charge as it grows
                let old = self.replace(gi, key, Vec::new(), &mut |_, t, before| {
                    changed.entry(t).or_insert(before);
                    Ok(())
                })?;
                for t in old.iter() {
                    if !doubt.contains(t) && !(self.in_base(t)? || self.kept.owned_by(t, lower)) {
                        doubt.insert(*t);
                        queue.extend(endpoints(t));
                    }
                }
            }
            if let Some(fb) = self.admit_deletion(&mut scratch, 0, sizes.bytes())? {
                return Ok(Err(fb));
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
                return Ok(Err(Fallback::text(format!(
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
                        // the scratch charge holds the table of changes, which grows
                        // after the deletion too
                        let grown = if changed.contains_key(&t) {
                            crate::Resized::NONE
                        } else {
                            crate::room_for_key(
                                &mut scratch,
                                changed.capacity(),
                                changed.len(),
                                CHANGE,
                            )?
                        };
                        changed.entry(t).or_insert(before);
                        grown.release(&mut scratch);
                        moved.push(t);
                        Ok(())
                    })?;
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
        // the scratch is freed, and its charge goes on for the table of changes
        drop((doubt, queue));
        scratch.try_set(table_bytes(changed.capacity(), CHANGE))?;
        Ok(Ok((changed, rounds, scratch)))
    }
}

#[cfg(test)]
#[path = "shacl_af_tests.rs"]
mod tests;

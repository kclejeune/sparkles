//! SHACL Advanced Features rules (the W3C Working Group Note of 2017, §8): `sh:rule` with
//! `sh:TripleRule` and `sh:SPARQLRule`, `sh:condition`, `sh:order` and `sh:deactivated`.
//!
//! [`Shapes::rules`] gives the rules of a shapes graph in the order they run. A rule
//! belongs to a shape, and its focus nodes are the shape's target nodes that conform to
//! every shape of its `sh:condition`. A triple rule evaluates its subject, predicate and
//! object node expressions at each focus node and infers every combination whose subject
//! is an IRI or a blank node and whose predicate is an IRI, as TopBraid's engine does. A
//! SPARQL rule runs its CONSTRUCT query once per focus node with `$this` pre-bound.
//!
//! The iteration of the rules, and where the inferred triples go, belong to the caller.
//! [`RuleData`] evaluates one rule over the state of a snapshot, and the reasoner's
//! `shacl-af` profile adds the inferred triples to the snapshot it reads next, through an
//! overlay of the facts derived so far.

use crate::data::DataGraph;
use crate::nodeeval::Scope;
use crate::nodeexpr::ExprId;
use crate::shapes::{Parser, ShapeId, Shapes, as_subject, literal_bool};
use crate::validate::{Cx, Engine, ValidateOptions};
use crate::vocab::{rdf, sh};
use anyhow::{Context as _, Result, anyhow, bail};
use oxrdf::Term;
use spargebra::Query;
use spargebra::term::TermPattern;
use sparkles_core::id::Id;
use sparkles_core::store::Snapshot;
use std::sync::Arc;

/// A rule of a shapes graph.
#[derive(Clone, Debug)]
pub struct Rule {
    /// the rule's node in the shapes graph
    pub node: Term,
    /// the shape whose targets are the rule's focus nodes
    pub shape: ShapeId,
    /// the shape's `sh:order`, 0 when it has none
    pub shape_order: f64,
    /// the rule's `sh:order`, 0 when it has none
    pub order: f64,
    /// the shapes of `sh:condition`
    pub conditions: Vec<ShapeId>,
    pub kind: RuleKind,
}

/// What a rule infers.
#[derive(Clone, Debug)]
pub enum RuleKind {
    /// `sh:TripleRule`: the node expressions of `sh:subject`, `sh:predicate` and
    /// `sh:object`
    Triple {
        subject: ExprId,
        predicate: ExprId,
        object: ExprId,
    },
    /// `sh:SPARQLRule`: the CONSTRUCT query of `sh:construct`
    Sparql { text: String, query: Box<Query> },
}

impl Rule {
    /// The key that orders the rules: the shape's order, then the rule's. Rules with
    /// equal keys run together.
    pub fn key(&self) -> (f64, f64) {
        (self.shape_order, self.order)
    }
}

impl Shapes {
    /// The shapes of the store graphs `graphs` (a graph that does not exist gives
    /// nothing) for their rules, with their SPIN rules translated to SPARQL rules
    /// ([`crate::spin`], whose queries get the declarations of `prefixes`). Blank nodes
    /// keep their store identity.
    pub fn for_rules(
        snap: &Snapshot,
        graphs: &[String],
        prefixes: &[(String, String)],
    ) -> Result<Shapes> {
        Self::for_rules_with_data(snap, graphs, &[], prefixes)
    }

    /// Like [`Shapes::for_rules`], also consulting `data_graphs` for `rdf:type` and
    /// `rdfs:subClassOf` when checking class-valued SPIN `spl:valueType` template arguments
    /// across separate shapes and data graphs.
    pub fn for_rules_with_data(
        snap: &Snapshot,
        graphs: &[String],
        data_graphs: &[String],
        prefixes: &[(String, String)],
    ) -> Result<Shapes> {
        let mut g = oxrdf::Graph::new();
        for iri in graphs {
            if sparkles_core::validation::graph_id(snap, iri).is_none() {
                continue;
            }
            g.extend(crate::data::read_graph(snap, Some(iri))?.iter());
        }
        if crate::spin::has_rules(&g) {
            let extra =
                (!data_graphs.is_empty()).then(|| crate::spin::ExtraTypes::new(snap, data_graphs));
            let spin = crate::spin::translate_with_extra_types(&g, extra.as_ref(), prefixes)?;
            g.extend(spin.iter());
        }
        let mut shapes = Parser::new(&g).parse(true)?;
        shapes.source_graph = graphs.first().cloned();
        Ok(shapes)
    }

    /// The active SHACL-AF rules of the shapes graph, ordered by [`Rule::key`] and then by
    /// their nodes. The rules of deactivated shapes and deactivated rules are left out.
    /// A rule the parser could not read fails here, and not when the shapes are read for
    /// validation.
    pub fn rules(&self) -> Result<&[Rule]> {
        match &self.rule_error {
            Some(e) => Err(anyhow!("{e}")),
            None => Ok(&self.rules),
        }
    }
}

fn number(t: &Term, what: &str) -> Result<f64> {
    match t {
        Term::Literal(l) => l
            .value()
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|n| n.is_finite())
            .ok_or_else(|| anyhow!("{what} {t} is not a number")),
        _ => bail!("{what} {t} is not a number"),
    }
}

impl Parser<'_> {
    /// Read every `sh:rule` of the shapes graph into [`Shapes::rules`].
    pub(crate) fn parse_rules(&mut self) -> Result<()> {
        let mut pairs = Vec::new();
        for t in self.g.g.triples_for_predicate(sh::RULE) {
            self.check_deadline()?;
            pairs.push((Term::from(t.subject.into_owned()), t.object.into_owned()));
        }
        pairs.sort_by_cached_key(|(s, r)| (s.to_string(), r.to_string()));
        self.check_deadline()?;
        for (s, r) in pairs {
            let shape = self
                .shape(&s)
                .with_context(|| format!("the shape {s} of a rule"))?;
            if self.out.shapes[shape].deactivated {
                continue;
            }
            if let Some(rule) = self
                .rule(shape, &r)
                .with_context(|| format!("the rule {r}"))?
            {
                self.out.rules.push(rule);
            }
        }
        self.out.rules.sort_by(|a, b| {
            let (x, y) = (a.key(), b.key());
            x.0.total_cmp(&y.0)
                .then(x.1.total_cmp(&y.1))
                .then_with(|| a.node.to_string().cmp(&b.node.to_string()))
        });
        Ok(())
    }

    fn rule(&mut self, shape: ShapeId, r: &Term) -> Result<Option<Rule>> {
        if as_subject(r).is_none() {
            bail!("a rule must be an IRI or a blank node");
        }
        if self
            .g
            .objects(r, sh::DEACTIVATED)
            .iter()
            .any(|t| literal_bool(t) == Some(true))
        {
            return Ok(None);
        }
        let s_node = self.out.shapes[shape].node.clone();
        let shape_order = match self.g.object(&s_node, sh::ORDER) {
            Some(t) => number(&t, "sh:order")?,
            None => 0.0,
        };
        let order = match self.g.objects(r, sh::ORDER).as_slice() {
            [] => 0.0,
            [t] => number(t, "sh:order")?,
            _ => bail!("sh:order has more than one value"),
        };
        let mut conditions = Vec::new();
        for c in self.g.objects(r, sh::CONDITION) {
            conditions.push(self.shape(&c).context("sh:condition")?);
        }
        let triple = self.g.is_instance(r, sh::TRIPLE_RULE);
        let sparql = self.g.is_instance(r, sh::SPARQL_RULE);
        let kind = match (triple, sparql) {
            (true, false) => {
                let mut part = |p| -> Result<ExprId> {
                    match self.g.objects(r, p).as_slice() {
                        [t] => self.af_expr(t).with_context(|| p.as_str().to_string()),
                        [] => bail!("a triple rule needs one {}", p.as_str()),
                        _ => bail!("{} has more than one value", p.as_str()),
                    }
                };
                RuleKind::Triple {
                    subject: part(sh::SUBJECT)?,
                    predicate: part(sh::PREDICATE)?,
                    object: part(sh::OBJECT)?,
                }
            }
            (false, true) => {
                let text = match self.g.objects(r, sh::CONSTRUCT).as_slice() {
                    [Term::Literal(l)] => l.value().to_string(),
                    [_] => bail!("sh:construct is not a string"),
                    [] => bail!("a SPARQL rule needs sh:construct"),
                    _ => bail!("sh:construct has more than one value"),
                };
                let prefixes = crate::sparql::prefixes(&self.g, r, self.deadline)?;
                let query = crate::sparql::parse(&text, &prefixes, &["this".to_string()])?;
                if !matches!(query, Query::Construct { .. }) {
                    bail!("sh:construct is not a CONSTRUCT query");
                }
                RuleKind::Sparql {
                    text,
                    query: Box::new(query),
                }
            }
            (true, true) => bail!("a rule is both a triple rule and a SPARQL rule"),
            (false, false) => {
                let types = self.g.objects(r, rdf::TYPE);
                bail!(
                    "unsupported rule type{}",
                    match types.first() {
                        Some(t) => format!(" {t}"),
                        None => " (the rule has no rdf:type)".into(),
                    }
                )
            }
        };
        Ok(Some(Rule {
            node: r.clone(),
            shape,
            shape_order,
            order,
            conditions,
            kind,
        }))
    }
}

/// A node a rule inferred.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Node {
    /// a term of the store
    Id(Id),
    /// a term the rule computed, which the store does not have
    Term(Term),
    /// a blank node of a CONSTRUCT template, named by the template's label and the
    /// solution's values of the query's variables, `None` where one is unbound: the same
    /// solution gives the same node, so that a rule with blank nodes reaches a fixed point
    Blank {
        label: String,
        solution: Vec<Option<Node>>,
    },
}

/// The data graph rules read: a snapshot and the graphs that make up the data graph.
pub struct RuleData {
    data: DataGraph,
    ids: Vec<Id>,
    opts: ValidateOptions,
    /// the CONSTRUCT queries run so far, which name the new blank nodes of each apart
    executions: std::sync::atomic::AtomicU64,
}

impl RuleData {
    /// The data graph of `snap` for the rules of `shapes`: the graph `data_graph` (see
    /// [`ValidateOptions::data_graph`]) with the graphs `extra`. Validation of the
    /// conditions runs on the caller's thread.
    pub fn new(
        snap: Arc<Snapshot>,
        shapes: &Shapes,
        data_graph: Option<&str>,
        extra: &[String],
        opts: &ValidateOptions,
    ) -> Result<RuleData> {
        let (data, ids) = DataGraph::new(snap, data_graph, extra, &[], shapes)?;
        let opts = ValidateOptions {
            parallel: false,
            ..opts.clone()
        };
        Ok(RuleData {
            data,
            ids,
            opts,
            executions: Default::default(),
        })
    }

    fn node(&self, id: Id) -> Result<Node> {
        if id.tag() == sparkles_core::id::Tag::Local {
            match self.data.term(id) {
                Some(t) => Ok(Node::Term(t)),
                None => bail!("cannot decode id {id:?}"),
            }
        } else {
            Ok(Node::Id(id))
        }
    }

    fn term_of(&self, id: Id) -> Result<Term> {
        self.data
            .term(id)
            .ok_or_else(|| anyhow!("cannot decode id {id:?}"))
    }
}

/// A reusable rule evaluation session over a [`RuleData`] snapshot, sharing compiled
/// paths, path suffix caches, and condition conformance memoization across all rules
/// evaluated in one round.
pub struct RuleSession<'a> {
    data: &'a RuleData,
    engine: Engine<'a>,
}

impl RuleSession<'_> {
    /// Evaluate `rule` over the session's data graph and pass each triple it infers to
    /// `emit`. Focus-separable SPARQL rules execute in bounded `$this` batches; all other
    /// rules fall back cleanly to per-focus execution.
    pub fn run(&self, rule: &Rule, emit: &mut dyn FnMut([Node; 3]) -> Result<()>) -> Result<()> {
        self.run_inner(rule, true, emit)
    }

    #[cfg(test)]
    pub(crate) fn run_per_focus(
        &self,
        rule: &Rule,
        emit: &mut dyn FnMut([Node; 3]) -> Result<()>,
    ) -> Result<()> {
        self.run_inner(rule, false, emit)
    }

    fn run_inner(
        &self,
        rule: &Rule,
        allow_batch: bool,
        emit: &mut dyn FnMut([Node; 3]) -> Result<()>,
    ) -> Result<()> {
        let mut cx = Cx::default();
        let focus = self.engine.focus_nodes(rule.shape)?;
        match &rule.kind {
            RuleKind::Triple {
                subject,
                predicate,
                object,
            } => {
                'focus: for (i, f) in focus.into_iter().enumerate() {
                    if i % 64 == 0 {
                        self.engine.check_limits()?;
                    }
                    for &c in &rule.conditions {
                        if !self.engine.conforms(c, f, &mut cx)? {
                            continue 'focus;
                        }
                    }
                    let scope = Scope::default();
                    let os = self.engine.eval(*object, f, &scope, &mut cx)?;
                    if os.is_empty() {
                        continue;
                    }
                    // the subjects that are not literals and the predicates that are
                    // IRIs, each once, so that every combination is a new triple
                    let mut ss = self.engine.eval(*subject, f, &scope, &mut cx)?;
                    ss.sort_unstable();
                    ss.dedup();
                    let mut keep = Vec::with_capacity(ss.len());
                    for s in ss {
                        if !matches!(self.data.term_of(s)?, Term::Literal(_)) {
                            keep.push(s);
                        }
                    }
                    let ss = keep;
                    let mut ps = self.engine.eval(*predicate, f, &scope, &mut cx)?;
                    ps.sort_unstable();
                    ps.dedup();
                    let mut keep = Vec::with_capacity(ps.len());
                    for p in ps {
                        if matches!(self.data.term_of(p)?, Term::NamedNode(_)) {
                            keep.push(p);
                        }
                    }
                    let ps = keep;
                    let mut os = os;
                    os.sort_unstable();
                    os.dedup();
                    let mut n = 0u32;
                    for s in &ss {
                        for p in &ps {
                            for o in &os {
                                n = n.wrapping_add(1);
                                if n.is_multiple_of(4096) {
                                    self.engine.check_limits()?;
                                }
                                emit([
                                    self.data.node(*s)?,
                                    self.data.node(*p)?,
                                    self.data.node(*o)?,
                                ])?;
                            }
                        }
                    }
                }
            }
            RuleKind::Sparql { query, .. } => {
                // Evaluate per-focus `sh:condition` filters before any batched execution.
                let mut eligible = Vec::new();
                'focus: for (i, f) in focus.into_iter().enumerate() {
                    if i % 64 == 0 {
                        self.engine.check_limits()?;
                    }
                    for &c in &rule.conditions {
                        if !self.engine.conforms(c, f, &mut cx)? {
                            continue 'focus;
                        }
                    }
                    eligible.push(f);
                }
                if eligible.is_empty() {
                    return Ok(());
                }
                if allow_batch
                    && eligible.len() >= 2
                    && crate::sparql::prepare_batched_construct(query).is_some()
                    && self.engine.sparql_batch_chunk().is_some()
                {
                    eligible.sort_unstable();
                    eligible.dedup();
                    self.data
                        .construct_batch(&self.engine, query, &eligible, emit)?;
                } else {
                    for (i, f) in eligible.into_iter().enumerate() {
                        if i % 64 == 0 {
                            self.engine.check_limits()?;
                        }
                        self.data.construct(&self.engine, query, f, emit)?;
                    }
                }
            }
        }
        Ok(())
    }
}

impl RuleData {
    /// Start a reusable evaluation session over this snapshot for `shapes`.
    pub fn session<'a>(&'a self, shapes: &'a Shapes) -> Result<RuleSession<'a>> {
        let engine = Engine::new(shapes, &self.data, self.ids.clone(), &self.opts)?;
        Ok(RuleSession { data: self, engine })
    }

    /// Evaluate `rule` over the data graph and pass each triple it infers to `emit`. A
    /// triple rule passes each triple once per focus node, a SPARQL rule once per solution
    /// and template triple, and the caller removes the duplicates, within its budget.
    pub fn run(
        &self,
        shapes: &Shapes,
        rule: &Rule,
        emit: &mut dyn FnMut([Node; 3]) -> Result<()>,
    ) -> Result<()> {
        self.session(shapes)?.run(rule, emit)
    }

    /// Evaluate a focus-separable CONSTRUCT rule in bounded sorted-`Id` chunks, falling
    /// back to per-focus [`Self::construct`] from any chunk that hits a recoverable query
    /// budget.
    fn construct_batch(
        &self,
        engine: &Engine<'_>,
        query: &Query,
        sorted_focus: &[Id],
        emit: &mut dyn FnMut([Node; 3]) -> Result<()>,
    ) -> Result<()> {
        let Query::Construct { template, .. } = query else {
            bail!("not a CONSTRUCT query");
        };
        let outcome =
            engine.run_construct_batch(query, sorted_focus, |table, ctx, local_map| {
                self.emit_construct_table_batch(engine, template, table, ctx, local_map, emit)
            })?;
        if let crate::sparql::ConstructBatchOutcome::FallbackFrom(start) = outcome {
            for (i, &f) in sorted_focus[start..].iter().enumerate() {
                if i % 64 == 0 {
                    engine.check_limits()?;
                }
                self.construct(engine, query, f, emit)?;
            }
        }
        Ok(())
    }

    fn emit_construct_table_batch(
        &self,
        engine: &Engine<'_>,
        template: &[spargebra::term::TriplePattern],
        table: &sparkles_core::sparql::table::Table,
        ctx: &sparkles_core::sparql::Ctx,
        local_map: Option<&rustc_hash::FxHashMap<Id, Id>>,
        emit: &mut dyn FnMut([Node; 3]) -> Result<()>,
    ) -> Result<()> {
        if table.is_empty() {
            return Ok(());
        }
        let c_this = table
            .col_of(ctx.var("this"))
            .ok_or_else(|| anyhow!("batched SHACL-AF rule result missing $this column"))?;
        let exec = self
            .executions
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        // Every named variable other than `$this`, sorted by name, matching per-focus
        // `table_vars` where `$this` is substituted out and prepended at `solution[0]`.
        let other_vars: Vec<(String, usize)> = table_vars(table, ctx)
            .into_iter()
            .filter(|(n, _)| n != "this")
            .collect();
        for row in 0..table.len() {
            if row % 4096 == 4095 {
                engine.check_limits()?;
            }
            let raw_this = table.get(row, c_this);
            if raw_this.is_undef() {
                bail!("batched SHACL-AF rule result had unbound $this");
            }
            let focus = local_map
                .and_then(|m| m.get(&raw_this).copied())
                .unwrap_or(raw_this);
            let focus_node = self.node(focus)?;
            let tag = format!("e{exec}f{}", focus.0);
            let value = |name: &str| -> Result<Option<Node>> {
                if name == "this" {
                    return Ok(Some(focus_node.clone()));
                }
                let Some(&(_, col)) = other_vars.iter().find(|(n, _)| n == name) else {
                    return Ok(None);
                };
                match Engine::fresh_result_term(ctx, table.get(row, col), &tag)? {
                    Some(t) => Ok(Some(self.node(self.data.resolve_shared(&t, true))?)),
                    None => Ok(None),
                }
            };
            let mut solution: Option<Vec<Option<Node>>> = None;
            let mut node = |tp: &TermPattern| -> Result<Option<Node>> {
                Ok(match tp {
                    TermPattern::Variable(v) => value(v.as_str())?,
                    TermPattern::NamedNode(n) => Some(
                        self.node(self.data.resolve_shared(&Term::NamedNode(n.clone()), true))?,
                    ),
                    TermPattern::Literal(l) => {
                        Some(self.node(self.data.resolve_shared(&Term::Literal(l.clone()), true))?)
                    }
                    TermPattern::BlankNode(b) => {
                        if solution.is_none() {
                            let mut s = Vec::with_capacity(1 + other_vars.len());
                            s.push(Some(focus_node.clone()));
                            for (n, _) in &other_vars {
                                s.push(value(n)?);
                            }
                            solution = Some(s);
                        }
                        Some(Node::Blank {
                            label: b.as_str().to_string(),
                            solution: solution.clone().unwrap_or_default(),
                        })
                    }
                    TermPattern::Triple(_) => bail!("triple terms in a rule's template"),
                })
            };
            for t in template {
                let Some(s) = node(&t.subject)? else { continue };
                let p = match &t.predicate {
                    spargebra::term::NamedNodePattern::NamedNode(n) => {
                        node(&TermPattern::NamedNode(n.clone()))?
                    }
                    spargebra::term::NamedNodePattern::Variable(v) => {
                        node(&TermPattern::Variable(v.clone()))?
                    }
                };
                let Some(p) = p else { continue };
                let Some(o) = node(&t.object)? else { continue };
                if !self.valid_subject(&s)? || !self.valid_predicate(&p)? {
                    continue;
                }
                emit([s, p, o])?;
            }
        }
        Ok(())
    }

    /// The triples of a CONSTRUCT query with `$this` pre-bound to `focus`.
    fn construct(
        &self,
        engine: &Engine<'_>,
        query: &Query,
        focus: Id,
        emit: &mut dyn FnMut([Node; 3]) -> Result<()>,
    ) -> Result<()> {
        let Query::Construct { template, .. } = query else {
            bail!("not a CONSTRUCT query");
        };
        let this = self.term_of(focus)?;
        let (table, ctx) = engine.run_query(query, &[("this", this)])?;
        let exec = self
            .executions
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        // a blank node the query made is new in each execution: its label is kept apart
        // from those of the other executions of the rule
        let tag = format!("e{exec}");
        // a blank node is named by every variable of the solution (with `$this` always
        // placed first at `solution[0]`), so that solutions differing only in a variable
        // the template does not use still differ and batched/per-focus keys match exactly
        let all: Vec<(String, usize)> = table_vars(&table, &ctx)
            .into_iter()
            .filter(|(n, _)| n != "this")
            .collect();
        let focus_node = self.node(focus)?;
        for row in 0..table.len() {
            if row % 4096 == 4095 {
                engine.check_limits()?;
            }
            let value = |name: &str| -> Result<Option<Node>> {
                if name == "this" {
                    return Ok(Some(focus_node.clone()));
                }
                let Some(&(_, col)) = all.iter().find(|(n, _)| n == name) else {
                    return Ok(None);
                };
                match Engine::fresh_result_term(&ctx, table.get(row, col), &tag)? {
                    Some(t) => Ok(Some(self.node(self.data.resolve_shared(&t, true))?)),
                    None => Ok(None),
                }
            };
            let mut solution: Option<Vec<Option<Node>>> = None;
            let mut node = |tp: &TermPattern| -> Result<Option<Node>> {
                Ok(match tp {
                    TermPattern::Variable(v) => value(v.as_str())?,
                    TermPattern::NamedNode(n) => Some(
                        self.node(self.data.resolve_shared(&Term::NamedNode(n.clone()), true))?,
                    ),
                    TermPattern::Literal(l) => {
                        Some(self.node(self.data.resolve_shared(&Term::Literal(l.clone()), true))?)
                    }
                    TermPattern::BlankNode(b) => {
                        if solution.is_none() {
                            let mut s = vec![Some(focus_node.clone())];
                            for (n, _) in &all {
                                s.push(value(n)?);
                            }
                            solution = Some(s);
                        }
                        Some(Node::Blank {
                            label: b.as_str().to_string(),
                            solution: solution.clone().unwrap_or_default(),
                        })
                    }
                    TermPattern::Triple(_) => bail!("triple terms in a rule's template"),
                })
            };
            for t in template {
                let Some(s) = node(&t.subject)? else { continue };
                let p = match &t.predicate {
                    spargebra::term::NamedNodePattern::NamedNode(n) => {
                        node(&TermPattern::NamedNode(n.clone()))?
                    }
                    spargebra::term::NamedNodePattern::Variable(v) => {
                        node(&TermPattern::Variable(v.clone()))?
                    }
                };
                let Some(p) = p else { continue };
                let Some(o) = node(&t.object)? else { continue };
                if !self.valid_subject(&s)? || !self.valid_predicate(&p)? {
                    continue;
                }
                emit([s, p, o])?;
            }
        }
        Ok(())
    }

    fn valid_subject(&self, n: &Node) -> Result<bool> {
        Ok(match n {
            Node::Id(id) => !matches!(self.term_of(*id)?, Term::Literal(_)),
            Node::Term(t) => !matches!(t, Term::Literal(_)),
            Node::Blank { .. } => true,
        })
    }

    fn valid_predicate(&self, n: &Node) -> Result<bool> {
        Ok(match n {
            Node::Id(id) => matches!(self.term_of(*id)?, Term::NamedNode(_)),
            Node::Term(t) => matches!(t, Term::NamedNode(_)),
            Node::Blank { .. } => false,
        })
    }
}

/// The variables of a query's result table that the query names, with their columns,
/// sorted by name. The engine's own variables start with a space.
fn table_vars(
    table: &sparkles_core::sparql::table::Table,
    ctx: &sparkles_core::sparql::Ctx,
) -> Vec<(String, usize)> {
    let mut out: Vec<(String, usize)> = (0..table.width())
        .map(|c| (ctx.var_name(table.vars[c]), c))
        .filter(|(n, _)| !n.starts_with(' ') && !n.is_empty())
        .collect();
    out.sort();
    out
}

#[cfg(test)]
mod batch_tests {
    use super::*;
    use crate::vocab::SH_NS;
    use rustc_hash::FxHashSet;
    use sparkles_core::io::{RdfFormat, Source};
    use sparkles_core::store::{Store, StoreOptions};
    use std::fmt::Write;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn load_ttl(ttl: &str) -> Store {
        let store = Store::in_memory(StoreOptions::default());
        store
            .load(&[Source::from_bytes(
                ttl.as_bytes().to_vec(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        store
    }

    fn collect_rule(
        session: &RuleSession<'_>,
        rule: &Rule,
        per_focus: bool,
    ) -> FxHashSet<[Node; 3]> {
        let mut out = FxHashSet::default();
        let mut emit = |triple: [Node; 3]| {
            out.insert(triple);
            Ok(())
        };
        if per_focus {
            session.run_per_focus(rule, &mut emit).unwrap();
        } else {
            session.run(rule, &mut emit).unwrap();
        }
        out
    }

    #[test]
    fn focus_separable_sparql_rule_batches_with_conditions_and_fresh_blanks_per_focus() {
        let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
        for i in 0..80 {
            writeln!(ttl, "ex:p{i} a ex:Person ; ex:city \"Paris\" .").unwrap();
            if i % 2 == 0 {
                writeln!(ttl, "ex:p{i} ex:active true .").unwrap();
            }
            if i % 4 == 0 {
                writeln!(ttl, "ex:p{i} ex:nick \"nick_{i}\" .").unwrap();
            }
            if i % 8 == 0 {
                writeln!(ttl, "ex:p{i} ex:city \"Lyon\" .").unwrap();
            }
        }
        let store = load_ttl(&ttl);
        let snap = store.snapshot();

        let shapes = Shapes::parse(
            &format!(
                "@prefix sh: <{SH_NS}> .
                 @prefix ex: <http://ex.org/> .
                 ex:ActiveCond a sh:NodeShape ;
                     sh:property [ sh:path ex:active ; sh:hasValue true ] .
                 ex:PersonShape a sh:NodeShape ;
                     sh:targetClass ex:Person ;
                     sh:rule [
                         a sh:SPARQLRule ;
                         sh:condition ex:ActiveCond ;
                         sh:construct '''
                             PREFIX ex: <http://ex.org/>
                             CONSTRUCT {{
                                 $this ex:address _:addr .
                                 _:addr ex:city ?c .
                                 _:addr ex:label ?lbl .
                             }}
                             WHERE {{
                                 $this ex:city ?c .
                                 OPTIONAL {{ $this ex:nick ?n }}
                                 BIND(COALESCE(?n, ?c) AS ?lbl)
                                 FILTER NOT EXISTS {{ $this ex:blocked true }}
                             }}
                         ''' ;
                     ] ."
            ),
            RdfFormat::Turtle,
            None,
        )
        .unwrap();
        let [rule] = shapes.rules().unwrap() else {
            panic!("expected one rule");
        };
        let rd = RuleData::new(snap, &shapes, None, &[], &ValidateOptions::default()).unwrap();
        let session = rd.session(&shapes).unwrap();

        crate::sparql::take_embedded_plans();
        let batched = collect_rule(&session, rule, false);
        let batched_plans = crate::sparql::take_embedded_plans();
        assert_eq!(
            batched_plans, 1,
            "focus-separable SPARQL rule should compile once across all 40 eligible focuses"
        );

        crate::sparql::take_embedded_plans();
        let scalar = collect_rule(&session, rule, true);
        let scalar_plans = crate::sparql::take_embedded_plans();
        assert_eq!(scalar_plans, 40, "40 of 80 persons pass sh:condition");

        assert_eq!(batched, scalar);

        // Verify distinct focus nodes sharing identical ?c ("Paris") and ?lbl ("Paris")
        // receive DISTINCT Node::Blank identities (never merged across focuses).
        let addr_pred = Node::Term(Term::NamedNode(oxrdf::NamedNode::new_unchecked(
            "http://ex.org/address",
        )));
        let addr_blanks: FxHashSet<&Node> = batched
            .iter()
            .filter(|t| t[1] == addr_pred)
            .map(|t| &t[2])
            .collect();
        // 40 active focuses * 1 "Paris" + 10 focuses (i % 8 == 0) * 1 "Lyon" = 50 distinct blanks.
        assert_eq!(addr_blanks.len(), 50);
    }

    #[test]
    fn non_separable_sparql_rules_fall_back_to_per_focus_execution() {
        let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
        for i in 0..20 {
            writeln!(ttl, "ex:n{i} a ex:Item ; ex:score {} , {} .", i, i + 100).unwrap();
        }
        let store = load_ttl(&ttl);
        let snap = store.snapshot();

        let queries = [
            // ORDER BY + LIMIT
            "PREFIX ex: <http://ex.org/> CONSTRUCT { $this ex:top ?s } WHERE { $this ex:score ?s } ORDER BY DESC(?s) LIMIT 1",
            // GROUP BY / aggregate
            "PREFIX ex: <http://ex.org/> CONSTRUCT { $this ex:cnt ?c } WHERE { SELECT $this (COUNT(?s) AS ?c) WHERE { $this ex:score ?s } GROUP BY $this }",
            // Subquery
            "PREFIX ex: <http://ex.org/> CONSTRUCT { $this ex:sub ?s } WHERE { { SELECT $this ?s WHERE { $this ex:score ?s } } }",
            // Volatile function BNODE()
            "PREFIX ex: <http://ex.org/> CONSTRUCT { $this ex:gen ?b } WHERE { $this ex:score ?s . BIND(BNODE() AS ?b) }",
            // Volatile function RAND()
            "PREFIX ex: <http://ex.org/> CONSTRUCT { $this ex:r ?r } WHERE { $this ex:score ?s . BIND(RAND() AS ?r) FILTER(?r >= 0) }",
        ];

        for (qi, q_text) in queries.iter().enumerate() {
            let shapes = Shapes::parse(
                &format!(
                    "@prefix sh: <{SH_NS}> .
                     @prefix ex: <http://ex.org/> .
                     ex:S a sh:NodeShape ;
                         sh:targetClass ex:Item ;
                         sh:rule [ a sh:SPARQLRule ; sh:construct '''{q_text}''' ] ."
                ),
                RdfFormat::Turtle,
                None,
            )
            .unwrap();
            let [rule] = shapes.rules().unwrap() else {
                panic!("expected one rule");
            };
            let RuleKind::Sparql { query, .. } = &rule.kind else {
                panic!("expected SPARQL rule");
            };
            assert!(
                crate::sparql::prepare_batched_construct(query).is_none(),
                "query #{qi} must not be classified as focus-separable: {q_text}"
            );

            let rd = RuleData::new(
                snap.clone(),
                &shapes,
                None,
                &[],
                &ValidateOptions::default(),
            )
            .unwrap();
            let session = rd.session(&shapes).unwrap();
            crate::sparql::take_embedded_plans();
            let actual = collect_rule(&session, rule, false);
            let plans = crate::sparql::take_embedded_plans();
            assert_eq!(plans, 20, "query #{qi} must run per-focus (20 plans)");
            // Deterministic non-separable queries (0, 1, 2) must match run_per_focus exactly.
            if qi <= 2 {
                let expected = collect_rule(&session, rule, true);
                assert_eq!(actual, expected, "query #{qi} output mismatch");
            } else {
                assert!(!actual.is_empty());
            }
        }
    }

    #[test]
    fn local_focus_zero_length_path_and_empty_where_batch_match_per_focus() {
        let store = load_ttl(
            "@prefix ex: <http://ex.org/> .
             ex:stored1 ex:p ex:mid .
             ex:mid ex:p ex:end .
             ex:stored2 a ex:Thing .",
        );
        let snap = store.snapshot();

        // Includes ex:ghost1 and ex:ghost2 which are NOT in the store (Tag::Local).
        let shapes = Shapes::parse(
            &format!(
                "@prefix sh: <{SH_NS}> .
                 @prefix ex: <http://ex.org/> .
                 ex:S a sh:NodeShape ;
                     sh:targetNode ex:stored1 , ex:stored2 , ex:ghost1 , ex:ghost2 ;
                     sh:rule [
                         a sh:SPARQLRule ;
                         sh:order 1 ;
                         sh:construct '''
                             PREFIX ex: <http://ex.org/>
                             CONSTRUCT {{ $this ex:marked \"yes\" }}
                             WHERE {{ }}
                         ''' ;
                     ] ;
                     sh:rule [
                         a sh:SPARQLRule ;
                         sh:order 2 ;
                         sh:construct '''
                             PREFIX ex: <http://ex.org/>
                             CONSTRUCT {{ $this ex:stepReach ?x }}
                             WHERE {{ $this ex:p/ex:p* ?x }}
                         ''' ;
                     ] ;
                     sh:rule [
                         a sh:SPARQLRule ;
                         sh:order 3 ;
                         sh:construct '''
                             PREFIX ex: <http://ex.org/>
                             CONSTRUCT {{ $this ex:reach ?x . $this ex:tag _:t . _:t ex:of ?x }}
                             WHERE {{ $this ex:p* ?x }}
                         ''' ;
                     ] ."
            ),
            RdfFormat::Turtle,
            None,
        )
        .unwrap();
        let rules = shapes.rules().unwrap();
        assert_eq!(rules.len(), 3);

        let rd = RuleData::new(snap, &shapes, None, &[], &ValidateOptions::default()).unwrap();
        let session = rd.session(&shapes).unwrap();
        let expected_plans = [1usize, 1usize, 4usize];
        for (idx, (rule, want_plans)) in rules.iter().zip(expected_plans).enumerate() {
            crate::sparql::take_embedded_plans();
            let batched = collect_rule(&session, rule, false);
            assert_eq!(
                crate::sparql::take_embedded_plans(),
                want_plans,
                "rule #{idx} unexpected plan count"
            );
            let scalar = collect_rule(&session, rule, true);
            assert_eq!(
                batched, scalar,
                "rule #{idx} mismatch on local/path/empty focus"
            );
        }
    }

    #[test]
    fn nullable_positive_bounded_range_on_absent_focus_falls_back_and_matches_per_focus() {
        let store = load_ttl(
            "@prefix ex: <http://ex.org/> .
             ex:s1 ex:p ex:m1 .
             ex:m1 ex:p ex:m2 .
             ex:s2 ex:q ex:m3 .",
        );
        let snap = store.snapshot();

        // Includes absent focus nodes ex:ghost1, ex:ghost2 on both sides of a nullable
        // positive bounded range `((ex:p?){1}|ex:q)` plus a non-nullable positive range
        // `(ex:p{1,2})` which should still batch in 1 plan.
        let shapes = Shapes::parse(
            &format!(
                "@prefix sh: <{SH_NS}> .
                 @prefix ex: <http://ex.org/> .
                 ex:S a sh:NodeShape ;
                     sh:targetNode ex:s1 , ex:s2 , ex:ghost1 , ex:ghost2 ;
                     sh:rule [
                         a sh:SPARQLRule ;
                         sh:order 1 ;
                         sh:construct '''
                             PREFIX ex: <http://ex.org/>
                             CONSTRUCT {{ $this ex:fwd ?x }}
                             WHERE {{ $this ((ex:p?){{1}}|ex:q) ?x }}
                         ''' ;
                     ] ;
                     sh:rule [
                         a sh:SPARQLRule ;
                         sh:order 2 ;
                         sh:construct '''
                             PREFIX ex: <http://ex.org/>
                             CONSTRUCT {{ $this ex:rev ?x }}
                             WHERE {{ ?x ((ex:p?){{1}}|ex:q) $this }}
                         ''' ;
                     ] ;
                     sh:rule [
                         a sh:SPARQLRule ;
                         sh:order 3 ;
                         sh:construct '''
                             PREFIX ex: <http://ex.org/>
                             CONSTRUCT {{ $this ex:pos ?x }}
                             WHERE {{ $this ex:p{{1,2}} ?x }}
                         ''' ;
                     ] ."
            ),
            RdfFormat::Turtle,
            None,
        )
        .unwrap();
        let rules = shapes.rules().unwrap();
        assert_eq!(rules.len(), 3);

        let rd = RuleData::new(snap, &shapes, None, &[], &ValidateOptions::default()).unwrap();
        let session = rd.session(&shapes).unwrap();
        let expected_plans = [4usize, 4usize, 1usize];
        for (idx, (rule, want_plans)) in rules.iter().zip(expected_plans).enumerate() {
            crate::sparql::take_embedded_plans();
            let actual = collect_rule(&session, rule, false);
            assert_eq!(
                crate::sparql::take_embedded_plans(),
                want_plans,
                "rule #{idx} unexpected plan count"
            );
            let scalar = collect_rule(&session, rule, true);
            assert_eq!(actual, scalar, "rule #{idx} scalar-vs-batched mismatch");
        }
    }

    #[test]
    fn construct_batch_falls_back_cleanly_on_later_chunk_parent_refusal_without_leaking() {
        // With query_memory = 512 KiB, chunk_size = 512.
        // Chunk 0 (512 focuses `a000..a511`, 1 row each) succeeds in batched mode.
        // Chunk 1 (32 focuses `z000..z031`, 500 rows each = 16,000 rows) fits within
        // `query_memory` when parent is unbounded, but exceeds `tight_limit`, forcing
        // later-chunk fallback after releasing 100% of batch parent reservations.
        let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
        for i in 0..512 {
            writeln!(
                ttl,
                "ex:a{i:03} a ex:Item , ex:Chunk0 ; ex:v \"small_{i}\" ."
            )
            .unwrap();
        }
        for i in 0..32 {
            writeln!(ttl, "ex:z{i:03} a ex:Item .").unwrap();
            for j in 0..500 {
                writeln!(ttl, "ex:z{i:03} ex:v \"big_{i}_{j}\" .").unwrap();
            }
        }
        let store = load_ttl(&ttl);
        let snap = store.snapshot();

        let shapes = Shapes::parse(
            &format!(
                "@prefix sh: <{SH_NS}> .
                 @prefix ex: <http://ex.org/> .
                 ex:S a sh:NodeShape ;
                     sh:targetClass ex:Item ;
                     sh:rule [
                         a sh:SPARQLRule ;
                         sh:construct '''
                             PREFIX ex: <http://ex.org/>
                             CONSTRUCT {{ $this ex:copy ?v }}
                             WHERE {{ $this ex:v ?v }}
                         ''' ;
                     ] ."
            ),
            RdfFormat::Turtle,
            None,
        )
        .unwrap();
        let [rule] = shapes.rules().unwrap() else {
            panic!("expected one rule");
        };

        let make_parent = |limit: u64| {
            let live = Arc::new(AtomicU64::new(0));
            let peak = Arc::new(AtomicU64::new(0));
            let refusals = Arc::new(AtomicU64::new(0));
            let live_after_refusal = Arc::new(AtomicU64::new(u64::MAX));
            let live_r = Arc::clone(&live);
            let peak_r = Arc::clone(&peak);
            let refusals_r = Arc::clone(&refusals);
            let first_after_r = Arc::clone(&live_after_refusal);
            let live_f = Arc::clone(&live);
            let domain = sparkles_budget::MemoryDomain::new();
            let handle = domain.parent(
                move |bytes| {
                    let had_refusal = refusals_r.load(Ordering::Relaxed) > 0;
                    let mut cur = live_r.load(Ordering::Relaxed);
                    loop {
                        let next = cur
                            .checked_add(bytes)
                            .ok_or(sparkles_budget::ParentRefused::Overflow)?;
                        if next > limit {
                            refusals_r.fetch_add(1, Ordering::Relaxed);
                            first_after_r.store(u64::MAX, Ordering::Relaxed);
                            return Err(sparkles_budget::ParentRefused::Limit {
                                limit,
                                requested: bytes,
                                scope: sparkles_budget::Scope::Work,
                            });
                        }
                        match live_r.compare_exchange_weak(
                            cur,
                            next,
                            Ordering::Relaxed,
                            Ordering::Relaxed,
                        ) {
                            Ok(_) => {
                                if had_refusal {
                                    let _ = first_after_r.compare_exchange(
                                        u64::MAX,
                                        cur,
                                        Ordering::Relaxed,
                                        Ordering::Relaxed,
                                    );
                                }
                                peak_r.fetch_max(next, Ordering::Relaxed);
                                return Ok(());
                            }
                            Err(actual) => cur = actual,
                        }
                    }
                },
                move |bytes| {
                    live_f.fetch_sub(bytes, Ordering::Relaxed);
                },
            );
            (handle, live, peak, refusals, live_after_refusal)
        };

        let query_mem = Some(512 * 1024u64);
        // 1. Measure single-focus scalar peak, chunk-0 peak, and full batched peak.
        let (p_scalar, _, scalar_peak, _, _) = make_parent(u64::MAX);
        let rd_scalar = RuleData::new(
            snap.clone(),
            &shapes,
            None,
            &[],
            &ValidateOptions {
                query_memory: query_mem,
                query_memory_parent: Some(p_scalar),
                ..Default::default()
            },
        )
        .unwrap();
        let expected = collect_rule(&rd_scalar.session(&shapes).unwrap(), rule, true);
        assert_eq!(expected.len(), 512 + 32 * 500);

        let c0_shapes = Shapes::parse(
            &format!(
                "@prefix sh: <{SH_NS}> .
                 @prefix ex: <http://ex.org/> .
                 ex:S0 a sh:NodeShape ;
                     sh:targetClass ex:Chunk0 ;
                     sh:rule [
                         a sh:SPARQLRule ;
                         sh:construct '''
                             PREFIX ex: <http://ex.org/>
                             CONSTRUCT {{ $this ex:copy ?v }}
                             WHERE {{ $this ex:v ?v }}
                         ''' ;
                     ] ."
            ),
            RdfFormat::Turtle,
            None,
        )
        .unwrap();
        let [c0_rule] = c0_shapes.rules().unwrap() else {
            panic!("expected one rule");
        };
        let (p_c0, _, c0_peak, _, _) = make_parent(u64::MAX);
        let rd_c0 = RuleData::new(
            snap.clone(),
            &c0_shapes,
            None,
            &[],
            &ValidateOptions {
                query_memory: query_mem,
                query_memory_parent: Some(p_c0),
                ..Default::default()
            },
        )
        .unwrap();
        let _ = collect_rule(&rd_c0.session(&c0_shapes).unwrap(), c0_rule, false);

        let (p_full, _, full_peak, _, _) = make_parent(u64::MAX);
        let rd_full = RuleData::new(
            snap.clone(),
            &shapes,
            None,
            &[],
            &ValidateOptions {
                query_memory: query_mem,
                query_memory_parent: Some(p_full),
                ..Default::default()
            },
        )
        .unwrap();
        let _ = collect_rule(&rd_full.session(&shapes).unwrap(), rule, false);

        let min_ok = scalar_peak
            .load(Ordering::Relaxed)
            .max(c0_peak.load(Ordering::Relaxed));
        let full_p = full_peak.load(Ordering::Relaxed);
        assert!(
            full_p > min_ok + 4096,
            "expected chunk-1 batched peak ({full_p}) > chunk-0/scalar peak ({min_ok})"
        );
        let tight_limit = min_ok + (full_p - min_ok) / 3;

        // 2. Run under tight_limit: chunk 0 succeeds in batched mode, chunk 1 hits parent
        //    refusal, batch context releases all parent reservations, and only chunk 1
        //    retries in scalar mode without re-emitting chunk 0.
        let (parent, live, peak, refusals, live_after_refusal) = make_parent(tight_limit);
        let opts = ValidateOptions {
            query_memory: query_mem,
            query_memory_parent: Some(parent),
            ..Default::default()
        };
        let rd = RuleData::new(snap.clone(), &shapes, None, &[], &opts).unwrap();
        let session = rd.session(&shapes).unwrap();
        crate::sparql::take_embedded_plans();
        let mut emitted_vec: Vec<[Node; 3]> = Vec::new();
        session
            .run(rule, &mut |triple| {
                emitted_vec.push(triple);
                Ok(())
            })
            .unwrap();
        let plans = crate::sparql::take_embedded_plans();
        drop(session);
        drop(rd);

        assert!(
            refusals.load(Ordering::Relaxed) >= 1,
            "expected chunk-1 parent refusal under tight_limit={tight_limit}"
        );
        assert_eq!(
            live_after_refusal.load(Ordering::Relaxed),
            0,
            "failed chunk-1 batch must release all parent reservations before scalar retry"
        );
        assert_eq!(
            plans,
            1 + 32,
            "expected 1 batched plan (chunk 0) + 32 scalar retry plans (chunk 1)"
        );
        assert!(peak.load(Ordering::Relaxed) <= tight_limit);
        assert_eq!(
            live.load(Ordering::Relaxed),
            0,
            "all parent memory reservations must be released"
        );
        // No duplicate emissions from chunk 0 and exact parity with scalar oracle.
        assert_eq!(emitted_vec.len(), expected.len());
        let got: FxHashSet<[Node; 3]> = emitted_vec.into_iter().collect();
        assert_eq!(got, expected);
    }
}

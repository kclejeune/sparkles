//! History queries in SPARQL (spec F06, Phase 3): the recorded changes of the dataset as
//! solutions.
//!
//! ```sparql
//! PREFIX hist: <urn:x-sparkles:history#>
//! SELECT ?name ?op ?commit ?time WHERE {
//!   SERVICE hist:changes {
//!     << <urn:alice> <urn:name> ?name >> hist:op ?op ; hist:commit ?commit ;
//!                                       hist:time ?time .
//!   }
//! }
//! ```
//!
//! Each solution is one net change a commit made: the reifier (RDF 1.2) stands for the
//! change event, whose triple is the triple added or removed. Constants in the triple
//! are looked up in the change log's index. The same triple can also be given with
//! `hist:subject`, `hist:predicate` and `hist:object` for clients without SPARQL 1.2
//! syntax. The other properties bind or restrict:
//!
//! * `hist:op`: `"add"` or `"remove"`;
//! * `hist:graph`: the graph (unbound for the default graph; the IRI
//!   `hist:defaultGraph` selects the default graph);
//! * `hist:commit` (`xsd:integer`), `hist:time` (`xsd:dateTime`), `hist:kind`,
//!   `hist:author`, `hist:message`: the commit (outputs only);
//! * `hist:from` and `hist:to`: the first and last commit read, as a commit number, an
//!   `xsd:dateTime`, or a selector string (`"head"`, `"commit:N"`, `"time:…"`). `to`
//!   defaults to the state the query reads, so `at=` limits history too;
//! * `hist:limit` and `hist:order` (`hist:ascending`, the default, or
//!   `hist:descending`, newest commits first).
//!
//! Without `hist:graph`, changes in every graph the caller may read are listed.
//!
//! The triple's terms, `hist:graph`, `hist:from` and `hist:to` may be variables that the
//! rest of the join group binds, as in `?s a ex:Person . SERVICE hist:changes { << ?s
//! ex:name ?n >> hist:commit ?c }`. The call is then attached to the group after join
//! ordering, as a path search is: it reads the group's solutions, looks up the changes
//! once per distinct binding of those variables, and extends each solution with the
//! changes of its binding. `hist:limit` applies to each lookup. A variable of `hist:from`
//! or `hist:to` must be bound by the group.
//!
//! `SERVICE hist:periods` answers with the periods during which each matching quad held,
//! folded from the same records:
//!
//! ```sparql
//! SELECT ?name ?from ?to WHERE {
//!   SERVICE hist:periods {
//!     << <urn:alice> <urn:name> ?name >> hist:from ?from ; hist:to ?to .
//!   }
//! }
//! ```
//!
//! There `hist:from` is the commit that added the quad and `hist:to` the last commit
//! whose state had it, unbound while it still holds in the state the query reads.
//! `hist:fromUnknown` and `hist:toUnknown` (`xsd:boolean`) say that a bound is unbound
//! because a commit whose changes are not recorded hides it. All four are outputs. The
//! triple, `hist:graph` and `hist:limit` are as in `hist:changes`, and the properties of
//! a single commit are not allowed.

use super::ctx::{Charge, Ctx};
use super::plan::{Kind, Node, PT, Planner};
use super::table::{Table, VarId};
use crate::error::{Error, Result};
use crate::id::Id;
use crate::store::{DiffOp, HistoryBound, HistoryChange, HistoryPeriod, HistoryQuery};
use oxrdf::vocab::xsd;
use oxrdf::{GraphName, Literal, NamedNode, Quad, Term};
use rustc_hash::FxHashMap;
use spargebra::algebra::GraphPattern;
use spargebra::term::{NamedNodePattern, TermPattern};

/// The namespace of the parameters (`PREFIX hist: <urn:x-sparkles:history#>`).
pub const NS: &str = "urn:x-sparkles:history#";
/// The SERVICE IRI of a history query.
pub const CHANGES: &str = "urn:x-sparkles:history#changes";
/// The SERVICE IRI of a query for periods.
pub const PERIODS: &str = "urn:x-sparkles:history#periods";
const DEFAULT_GRAPH: &str = "urn:x-sparkles:history#defaultGraph";
const RDF_REIFIES: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies";

/// Whether a SERVICE name is the query for recorded changes.
pub fn is_changes(name: &NamedNodePattern) -> bool {
    matches!(name, NamedNodePattern::NamedNode(n) if n.as_str() == CHANGES)
}

/// Whether a SERVICE name is the query for periods.
pub fn is_periods(name: &NamedNodePattern) -> bool {
    matches!(name, NamedNodePattern::NamedNode(n) if n.as_str() == PERIODS)
}

fn bad(m: impl std::fmt::Display) -> Error {
    Error::invalid(format!("hist:changes: {m}"))
}

/// The variables of a call of `hist:periods` that only it has.
#[derive(Clone, Copy, Debug, Default)]
pub struct PeriodVars {
    pub from: Option<VarId>,
    pub to: Option<VarId>,
    pub from_unknown: Option<VarId>,
    pub to_unknown: Option<VarId>,
}

/// One position of the change's quad, or a filter on the operation.
#[derive(Clone, Debug, PartialEq)]
pub enum Slot {
    Any,
    Var(VarId),
    Const(Term),
}

/// A planned history query.
#[derive(Clone, Debug)]
pub struct HistorySpec {
    pub s: Slot,
    pub p: Slot,
    pub o: Slot,
    /// `Const` of a graph name; the default graph is the IRI `hist:defaultGraph`
    pub g: Slot,
    pub op: Slot,
    pub commit: Option<VarId>,
    pub time: Option<VarId>,
    pub kind: Option<VarId>,
    pub author: Option<VarId>,
    pub message: Option<VarId>,
    pub from: Option<HistoryBound>,
    pub to: Option<HistoryBound>,
    /// `hist:from` and `hist:to` given as variables, which the group must bind
    pub from_var: Option<VarId>,
    pub to_var: Option<VarId>,
    pub limit: Option<u64>,
    pub descending: bool,
    /// the call is `hist:periods`, with these outputs
    pub periods: Option<PeriodVars>,
    /// the variables of the slots and bounds that the rest of the group binds: read from
    /// the input rows (set when the call is attached)
    pub inputs: Vec<VarId>,
}

impl HistorySpec {
    /// The variables the call may read from the rest of its group.
    fn readable(&self) -> Vec<VarId> {
        let mut v: Vec<VarId> = [&self.s, &self.p, &self.o, &self.g]
            .into_iter()
            .filter_map(|s| match s {
                Slot::Var(v) => Some(*v),
                _ => None,
            })
            .chain(self.from_var)
            .chain(self.to_var)
            .collect();
        v.sort_unstable();
        v.dedup();
        v
    }

    /// The variables the call binds.
    fn outputs(&self) -> Vec<VarId> {
        let mut vars: Vec<VarId> = Vec::new();
        for s in [&self.s, &self.p, &self.o, &self.g, &self.op] {
            if let Slot::Var(v) = s {
                vars.push(*v);
            }
        }
        vars.extend(
            [self.commit, self.time, self.kind, self.author, self.message]
                .into_iter()
                .flatten(),
        );
        if let Some(p) = &self.periods {
            vars.extend(
                [p.from, p.to, p.from_unknown, p.to_unknown]
                    .into_iter()
                    .flatten(),
            );
        }
        vars.sort_unstable();
        vars.dedup();
        vars
    }

    /// Whether the call may read the rest of its group. It is attached after the join
    /// order, which decides.
    pub fn needs_input(&self) -> bool {
        !self.readable().is_empty()
    }
}

pub(super) fn slot(p: &Planner<'_>, t: &TermPattern, name: &str) -> Result<Slot> {
    Ok(match t {
        // a variable the planner replaced by its value is that value
        TermPattern::Variable(_) => match p.term_pattern(t) {
            PT::V(v) => Slot::Var(v),
            PT::C(id) => match p.ctx.term_checked(id)? {
                Some(t) => Slot::Const(t),
                None => return Err(bad(format!("{name} has no value"))),
            },
        },
        TermPattern::BlankNode(_) => Slot::Any,
        TermPattern::NamedNode(n) => Slot::Const(Term::NamedNode(n.clone())),
        TermPattern::Literal(l) => Slot::Const(Term::Literal(l.clone())),
        TermPattern::Triple(_) => return Err(bad(format!("{name} cannot be a triple term"))),
    })
}

fn bound(t: &TermPattern, name: &str) -> Result<HistoryBound> {
    match t {
        TermPattern::Literal(l) => bound_term(&Term::Literal(l.clone()), name),
        _ => Err(bad(format!(
            "hist:{name} takes a commit number, an xsd:dateTime or a selector string"
        ))),
    }
}

/// A bound from a constant, or from the value a variable has in the group.
fn bound_term(t: &Term, name: &str) -> Result<HistoryBound> {
    let Term::Literal(l) = t else {
        return Err(bad(format!(
            "hist:{name} takes a commit number, an xsd:dateTime or a selector string, not {t}"
        )));
    };
    let dt = l.datatype();
    if dt == xsd::DATE_TIME || dt == xsd::DATE_TIME_STAMP {
        let ms = crate::commit::parse_rfc3339_ms(l.value())
            .ok_or_else(|| bad(format!("hist:{name}: invalid date-time {}", l.value())))?;
        return Ok(HistoryBound::Time(ms));
    }
    if dt == xsd::STRING {
        let at: crate::history::At = l.value().parse()?;
        return Ok(match at {
            crate::history::At::Time(ms) => HistoryBound::Time(ms),
            crate::history::At::Snapshot(n) => {
                return Err(bad(format!(
                    "hist:{name}: snapshot:{n} is not known to a query; give its commit"
                )));
            }
            a => HistoryBound::At(a),
        });
    }
    l.value()
        .trim()
        .parse::<u64>()
        .map(HistoryBound::Commit)
        .map_err(|_| bad(format!("hist:{name} takes a non-negative commit number")))
}

/// Plan `SERVICE hist:changes { … }`, or `SERVICE hist:periods { … }` with `periods`.
pub(super) fn history_leaf(p: &Planner<'_>, inner: &GraphPattern, periods: bool) -> Result<Node> {
    leaf(p, inner, periods).map_err(|e| match e {
        Error::Invalid(m) if periods => match m.strip_prefix("hist:changes: ") {
            Some(m) => Error::invalid(format!("hist:periods: {m}")),
            None => Error::Invalid(m),
        },
        e => e,
    })
}

fn leaf(p: &Planner<'_>, inner: &GraphPattern, periods: bool) -> Result<Node> {
    let GraphPattern::Bgp { patterns } = inner else {
        return Err(bad(
            "the block must hold one change pattern: << s p o >> with hist: properties",
        ));
    };
    // the reifier of the change, from `<< s p o >>` (rdf:reifies a triple term)
    let reified: Vec<_> = patterns
        .iter()
        .filter(|tp| {
            matches!(&tp.predicate, NamedNodePattern::NamedNode(n) if n.as_str() == RDF_REIFIES)
        })
        .collect();
    if reified.len() > 1 {
        return Err(bad("one change pattern per SERVICE"));
    }
    let event = match reified.first() {
        Some(tp) => tp.subject.clone(),
        None => match patterns.first() {
            Some(tp) => tp.subject.clone(),
            None => return Err(bad("missing the change pattern")),
        },
    };
    let mut spec = HistorySpec {
        s: Slot::Any,
        p: Slot::Any,
        o: Slot::Any,
        g: Slot::Any,
        op: Slot::Any,
        commit: None,
        time: None,
        kind: None,
        author: None,
        message: None,
        from: None,
        to: None,
        from_var: None,
        to_var: None,
        limit: None,
        descending: false,
        periods: periods.then(PeriodVars::default),
        inputs: Vec::new(),
    };
    if let Some(tp) = reified.first() {
        let TermPattern::Triple(t) = &tp.object else {
            return Err(bad("rdf:reifies takes a triple term"));
        };
        spec.s = slot(p, &t.subject, "the subject")?;
        spec.p = match &t.predicate {
            NamedNodePattern::NamedNode(n) => Slot::Const(Term::NamedNode(n.clone())),
            NamedNodePattern::Variable(v) => {
                slot(p, &TermPattern::Variable(v.clone()), "the predicate")?
            }
        };
        spec.o = slot(p, &t.object, "the object")?;
    }
    let mut seen = std::collections::HashSet::new();
    let out = |t: &TermPattern, name: &str| -> Result<VarId> {
        match slot(p, t, name)? {
            Slot::Var(v) => Ok(v),
            _ => Err(bad(format!("hist:{name} must be a variable"))),
        }
    };
    for tp in patterns {
        if reified.iter().any(|r| std::ptr::eq(*r, tp)) {
            continue;
        }
        if tp.subject != event {
            return Err(bad(
                "every property must describe the one change (one change pattern per SERVICE)",
            ));
        }
        let NamedNodePattern::NamedNode(pn) = &tp.predicate else {
            return Err(bad("a property must be a hist: IRI, not a variable"));
        };
        let Some(name) = pn.as_str().strip_prefix(NS) else {
            return Err(bad(format!("unknown property <{}>", pn.as_str())));
        };
        if !seen.insert(name.to_string()) {
            return Err(bad(format!("hist:{name} is given twice")));
        }
        let o = &tp.object;
        if let Some(vars) = &mut spec.periods {
            let var = match name {
                "from" => Some(&mut vars.from),
                "to" => Some(&mut vars.to),
                "fromUnknown" => Some(&mut vars.from_unknown),
                "toUnknown" => Some(&mut vars.to_unknown),
                "subject" | "predicate" | "object" | "graph" | "limit" => None,
                "op" | "commit" | "time" | "kind" | "author" | "message" | "order" => {
                    return Err(bad(format!(
                        "hist:{name} describes one change; use hist:changes for it"
                    )));
                }
                other => return Err(bad(format!("unknown property hist:{other}"))),
            };
            if let Some(var) = var {
                *var = Some(out(o, name)?);
                continue;
            }
        }
        match name {
            "subject" | "predicate" | "object" if !reified.is_empty() => {
                return Err(bad(format!(
                    "hist:{name} and << s p o >> both give the triple"
                )));
            }
            "subject" => spec.s = slot(p, o, "hist:subject")?,
            "predicate" => {
                spec.p = slot(p, o, "hist:predicate")?;
                if matches!(&spec.p, Slot::Const(t) if !matches!(t, Term::NamedNode(_))) {
                    return Err(bad("hist:predicate takes an IRI"));
                }
            }
            "object" => spec.o = slot(p, o, "hist:object")?,
            "graph" => {
                spec.g = slot(p, o, "hist:graph")?;
                if matches!(&spec.g, Slot::Const(Term::Literal(_))) {
                    return Err(bad("hist:graph takes an IRI or a variable"));
                }
            }
            "op" => {
                spec.op = slot(p, o, "hist:op")?;
                if let Slot::Const(t) = &spec.op
                    && !matches!(t, Term::Literal(l) if l.value() == "add" || l.value() == "remove")
                {
                    return Err(bad("hist:op is \"add\" or \"remove\""));
                }
            }
            "commit" => spec.commit = Some(out(o, name)?),
            "time" => spec.time = Some(out(o, name)?),
            "kind" => spec.kind = Some(out(o, name)?),
            "author" => spec.author = Some(out(o, name)?),
            "message" => spec.message = Some(out(o, name)?),
            "from" | "to" if matches!(o, TermPattern::Variable(_)) => {
                let (var, b) = match name {
                    "from" => (&mut spec.from_var, &mut spec.from),
                    _ => (&mut spec.to_var, &mut spec.to),
                };
                match slot(p, o, name)? {
                    Slot::Var(v) => *var = Some(v),
                    Slot::Const(t) => *b = Some(bound_term(&t, name)?),
                    Slot::Any => unreachable!("a variable"),
                }
            }
            "from" => spec.from = Some(bound(o, name)?),
            "to" => spec.to = Some(bound(o, name)?),
            "limit" => {
                let TermPattern::Literal(l) = o else {
                    return Err(bad("hist:limit takes a non-negative integer"));
                };
                spec.limit = Some(
                    l.value()
                        .trim()
                        .parse()
                        .map_err(|_| bad("hist:limit takes a non-negative integer"))?,
                );
            }
            "order" => {
                spec.descending = match o {
                    TermPattern::NamedNode(n) if n.as_str() == format!("{NS}descending") => true,
                    TermPattern::NamedNode(n) if n.as_str() == format!("{NS}ascending") => false,
                    _ => return Err(bad("hist:order is hist:ascending or hist:descending")),
                }
            }
            other => return Err(bad(format!("unknown property hist:{other}"))),
        }
    }
    let vars = spec.outputs();
    let desc = format!("history {spec:?}");
    let est = spec.limit.map_or(1000.0, |l| l as f64);
    let mut n = Node::leaf(
        Kind::HistoryChanges(Box::new(spec.clone())),
        vars,
        est,
        desc,
    );
    // the default graph, an author and a message can be missing
    for v in [
        match spec.g {
            Slot::Var(v) => Some(v),
            _ => None,
        },
        spec.author,
        spec.message,
        // an open or unknown bound
        spec.periods.and_then(|p| p.from),
        spec.periods.and_then(|p| p.to),
    ]
    .into_iter()
    .flatten()
    {
        n.certain.retain(|c| *c != v);
    }
    n.cost = est * 8.0;
    Ok(n)
}

/// Attach a call whose variables the rest of its group may bind to that group's plan
/// `left`. A call that reads none of them is joined with the group as a leaf.
pub(super) fn attach(p: &Planner<'_>, left: Node, call: Node) -> Result<Node> {
    let Kind::HistoryChanges(spec) = &call.kind else {
        unreachable!("a history query");
    };
    for (v, name) in [(spec.from_var, "from"), (spec.to_var, "to")] {
        if let Some(v) = v
            && !left.vars.contains(&v)
        {
            return Err(bad(format!(
                "hist:{name} ?{} is not bound by the rest of the group; bind it, for example with VALUES",
                p.ctx.var_name(v)
            )));
        }
    }
    let inputs: Vec<VarId> = spec
        .readable()
        .into_iter()
        .filter(|v| left.vars.contains(v))
        .collect();
    if inputs.is_empty() {
        return Ok(super::plan::join(left, call, p.ctx));
    }
    let mut spec = (**spec).clone();
    spec.inputs = inputs;
    let mut vars = left.vars.clone();
    for v in &call.vars {
        if !vars.contains(v) {
            vars.push(*v);
        }
    }
    let mut certain = left.certain.clone();
    certain.extend(call.certain.iter().copied());
    let est = (left.est * 10.0).max(1.0);
    Ok(Node {
        dist: vars.iter().map(|&v| (v, est)).collect(),
        cost: left.cost + est * 8.0,
        vars,
        certain,
        sorted: Vec::new(),
        est,
        desc: format!("history {spec:?}"),
        kind: Kind::HistoryChanges(Box::new(spec)),
        children: vec![left],
    })
}

/// Run a planned history query on the change log of the query's snapshot. With `input`
/// (an attached call), the changes are looked up once per distinct binding of the
/// input variables, and each input row is extended with the changes that agree with it.
pub(super) fn run(
    ctx: &Ctx,
    spec: &HistorySpec,
    input: Option<&Table>,
    vars: &[VarId],
) -> Result<Table> {
    check_evidence_access(ctx, ctx.graphs.as_deref())?;
    let Some(input) = input else {
        range_vars_bound(ctx, spec)?;
        let t = lookup(ctx, spec, vars)?;
        ctx.produced(t.len())?;
        return Ok(t);
    };
    let outputs = spec.outputs();
    let key_cols: Vec<Option<usize>> = spec.inputs.iter().map(|v| input.col_of(*v)).collect();
    let mut memo: FxHashMap<Vec<Id>, Table> = FxHashMap::default();
    let mut out = Table::new(vars.to_vec());
    let mut row = vec![Id::UNDEF; vars.len()];
    let mut rows = 0usize;
    for i in 0..input.len() {
        if i % 1024 == 0 {
            ctx.check()?;
            ctx.check_output(out.len(), out.width())?;
        }
        let key: Vec<Id> = key_cols
            .iter()
            .map(|c| c.map_or(Id::UNDEF, |c| input.cols[c][i]))
            .collect();
        if !memo.contains_key(&key) {
            let t = match bind(ctx, spec, &key)? {
                // the lookup binds the call's variables but those whose values the row
                // gave as constants
                Some((s, decode)) => {
                    let t = lookup(ctx, &s, &s.outputs())?;
                    drop(s);
                    drop(decode);
                    t
                }
                None => Table::empty(outputs.clone()),
            };
            rows += t.len();
            ctx.check_rows(rows)?;
            memo.insert(key.clone(), t);
        }
        let t = &memo[&key];
        'sol: for j in 0..t.len() {
            for (o, v) in vars.iter().enumerate() {
                let have = input.col_of(*v).map_or(Id::UNDEF, |c| input.cols[c][i]);
                let got = t.col_of(*v).map_or(Id::UNDEF, |c| t.get(j, c));
                row[o] = match (have.is_undef(), got.is_undef()) {
                    (_, true) => have,
                    (true, false) => got,
                    (false, false) if have == got => have,
                    // the change disagrees with the row on a variable both bind
                    (false, false) => continue 'sol,
                };
            }
            out.push_row(&row);
        }
    }
    ctx.produced(out.len())?;
    Ok(out)
}

/// A call without input fails when its range names a variable, which nothing binds.
pub(super) fn range_vars_bound(ctx: &Ctx, spec: &HistorySpec) -> Result<()> {
    if let Some(v) = spec.from_var.or(spec.to_var) {
        return Err(bad(format!(
            "?{} in hist:from or hist:to is not bound by the rest of the group",
            ctx.var_name(v)
        )));
    }
    Ok(())
}

/// The call with the values of one binding of its input variables as constants, together
/// with the decode credit that must stay alive until the bound spec is dropped. An
/// unbound value leaves its variable to the lookup. `None` when no change can match,
/// such as a literal in the predicate's place.
pub(super) fn bind<'a>(
    ctx: &'a Ctx,
    spec: &HistorySpec,
    key: &[Id],
) -> Result<Option<(HistorySpec, Charge<'a>)>> {
    let mut s = spec.clone();
    s.inputs.clear();
    let decode = ctx.charge(0)?;
    for (v, k) in spec.inputs.iter().zip(key) {
        if k.is_undef() {
            continue;
        }
        let Some(t) = ctx.term_checked_into(*k, &decode)? else {
            return Ok(None);
        };
        for slot in [&mut s.s, &mut s.p, &mut s.o, &mut s.g] {
            if *slot == Slot::Var(*v) {
                *slot = Slot::Const(t.clone());
            }
        }
        if spec.from_var == Some(*v) {
            s.from = Some(bound_term(&t, "from")?);
            s.from_var = None;
        }
        if spec.to_var == Some(*v) {
            s.to = Some(bound_term(&t, "to")?);
            s.to_var = None;
        }
    }
    if let Some(v) = s.from_var.or(s.to_var) {
        return Err(bad(format!(
            "?{} in hist:from or hist:to is unbound in a solution of the group",
            ctx.var_name(v)
        )));
    }
    let ok = match &s.p {
        Slot::Const(t) => matches!(t, Term::NamedNode(_)),
        _ => true,
    } && !matches!(&s.g, Slot::Const(Term::Literal(_)))
        && !matches!(&s.s, Slot::Const(Term::Literal(_)));
    Ok(ok.then_some((s, decode)))
}

/// Refuse history execution for restricted callers when support-aware projection
/// visibility may apply on the current snapshot or earlier commits of the change log.
pub(super) fn check_evidence_access(
    ctx: &Ctx,
    access: Option<&crate::access::GraphAccess>,
) -> Result<()> {
    if access.is_some_and(|a| ctx.snap.has_evidence_visibility_for_access(a)) {
        return Err(Error::NotPermitted(
            "history queries are not available to a caller whose view is subject to \
             support-aware projection visibility"
                .into(),
        ));
    }
    Ok(())
}

/// One lookup in the change log: the changes that match the call's constants, as rows
/// of `vars`.
fn lookup(ctx: &Ctx, spec: &HistorySpec, vars: &[VarId]) -> Result<Table> {
    let log = change_log(ctx)?;
    let q = history_query(ctx, spec);
    check_evidence_access(ctx, q.access.as_deref())?;
    if spec.limit == Some(0) {
        return Ok(Table::empty(vars.to_vec()));
    }
    if spec.periods.is_some() {
        return lookup_periods(ctx, spec, log, &q, vars);
    }
    // Read through the same pinned pager as the cursor. Keep only the output
    // table across pages, and stop before a record beyond the caller's limit.
    let mut remaining = q.limit;
    let page_credit = ctx.charge(0)?;
    let mut pages = log.pages_checked(q, ctx.snap.commit, &|| ctx.check())?;
    let mut t = Table::new(vars.to_vec());
    let rows = RowMaker::new(spec, vars);
    let _row = ctx.charge((vars.len() * size_of::<Id>()) as u64)?;
    let mut row = vec![Id::UNDEF; vars.len()];
    let mut total = 0usize;
    while remaining > 0 && !pages.done() {
        let page = pages.next_checked(4096, remaining, Some(&|| ctx.check()), &mut |b| {
            page_credit.resize(b)
        })?;
        total = total.saturating_add(page.changes.len());
        ctx.check_rows(total)?;
        remaining -= page.changes.len();
        for c in &page.changes {
            ctx.check()?;
            if rows.fill(ctx, c, &mut row) {
                t.push_row(&row);
            }
            ctx.check()?;
        }
        drop(page);
        pages.page_dropped(&mut |b| page_credit.resize(b))?;
    }
    Ok(t)
}

/// One lookup of `hist:periods`. The matching changes stay in memory until the periods
/// are folded, charged to the query and held to the history cache's capacity.
fn lookup_periods(
    ctx: &Ctx,
    spec: &HistorySpec,
    log: &std::sync::Arc<crate::store::ChangeLog>,
    q: &HistoryQuery,
    vars: &[VarId],
) -> Result<Table> {
    let credit = ctx.charge(0)?;
    let held = std::cell::Cell::new(0u64);
    let admit = |bytes: u64| {
        // the charge grows in steps, since every change adds to it
        if bytes > held.get() {
            let next = bytes.saturating_add(64 << 10);
            credit.resize(next)?;
            held.set(next);
        }
        Ok(())
    };
    let found = log.periods(q, q, &ctx.snap, Some(&admit))?;
    ctx.check_rows(found.periods.len())?;
    let mut t = Table::new(vars.to_vec());
    let rows = RowMaker::new(spec, vars);
    let _row = ctx.charge((vars.len() * size_of::<Id>()) as u64)?;
    let mut row = vec![Id::UNDEF; vars.len()];
    for (i, p) in found.periods.iter().enumerate() {
        if i % 1024 == 0 {
            ctx.check()?;
            ctx.check_output(t.len(), t.width())?;
        }
        if rows.fill_period(ctx, p, &mut row) {
            t.push_row(&row);
        }
    }
    ctx.check()?;
    Ok(t)
}

/// The change log a history query reads.
pub(super) fn change_log(ctx: &Ctx) -> Result<&std::sync::Arc<crate::store::ChangeLog>> {
    ctx.snap.change_log.as_ref().ok_or_else(|| {
        Error::HistoryUnsupported("history queries need a store with a change log".into())
    })
}

/// The change log query of a call: its constants, its range of commits with `head`
/// resolved to the state the query reads, and its limit, at most one more than the row
/// budget so that passing the budget fails.
pub(super) fn history_query(ctx: &Ctx, spec: &HistorySpec) -> HistoryQuery {
    let terms = |s: &Slot| match s {
        Slot::Const(t) => vec![t.clone()],
        _ => Vec::new(),
    };
    let q = HistoryQuery {
        subjects: terms(&spec.s),
        predicates: match &spec.p {
            Slot::Const(Term::NamedNode(n)) => vec![n.clone()],
            _ => Vec::new(),
        },
        objects: terms(&spec.o),
        graphs: match &spec.g {
            Slot::Const(Term::NamedNode(n)) if n.as_str() == DEFAULT_GRAPH => {
                vec![GraphName::DefaultGraph]
            }
            Slot::Const(Term::NamedNode(n)) => vec![GraphName::NamedNode(n.clone())],
            Slot::Const(Term::BlankNode(b)) => vec![GraphName::BlankNode(b.clone())],
            _ => Vec::new(),
        },
        from: spec.from.clone(),
        to: spec.to.clone(),
        op: match &spec.op {
            Slot::Const(Term::Literal(l)) if l.value() == "add" => Some(DiffOp::Add),
            Slot::Const(_) => Some(DiffOp::Remove),
            _ => None,
        },
        // one more than the row budget, so that passing it fails
        limit: spec.limit.map_or(ctx.max_rows.saturating_add(1), |l| {
            (l as usize).min(ctx.max_rows.saturating_add(1))
        }),
        descending: spec.descending,
        access: ctx.graphs.clone(),
        cancel: Some(ctx.cancel.clone()),
        cancellation: ctx.cancellation.clone(),
        deadline: ctx.current_deadline(),
    };
    // a `head` bound means the state the query reads
    let resolve = |b: &Option<HistoryBound>| match b {
        Some(HistoryBound::At(a)) => Some(match a {
            crate::history::At::Commit(n) => HistoryBound::Commit(*n),
            _ => HistoryBound::Commit(ctx.snap.commit),
        }),
        b => b.clone(),
    };
    HistoryQuery {
        from: resolve(&q.from),
        to: resolve(&q.to),
        ..q
    }
}

/// Where each part of a recorded change goes in a row of the call's variables.
pub(super) struct RowMaker {
    cs: Option<usize>,
    cp: Option<usize>,
    co: Option<usize>,
    cg: Option<usize>,
    cop: Option<usize>,
    ccommit: Option<usize>,
    ctime: Option<usize>,
    ckind: Option<usize>,
    cauthor: Option<usize>,
    cmessage: Option<usize>,
    /// `hist:from`, `hist:to`, `hist:fromUnknown` and `hist:toUnknown` of a period
    period: [Option<usize>; 4],
}

/// Set the cell of a variable. One used twice must get the same term.
fn put(row: &mut [Id], c: Option<usize>, id: Id) -> bool {
    match c {
        Some(i) if row[i].is_undef() => {
            row[i] = id;
            true
        }
        Some(i) => row[i] == id,
        None => true,
    }
}

fn commit_id(ctx: &Ctx, commit: u64) -> Id {
    Id::from_i64(commit as i64).unwrap_or_else(|| {
        ctx.intern_term(&Term::Literal(Literal::new_typed_literal(
            commit.to_string(),
            xsd::INTEGER,
        )))
    })
}

impl RowMaker {
    pub(super) fn new(spec: &HistorySpec, vars: &[VarId]) -> Self {
        let col = |v: Option<VarId>| v.and_then(|v| vars.iter().position(|x| *x == v));
        let slot_col = |s: &Slot| match s {
            Slot::Var(v) => col(Some(*v)),
            _ => None,
        };
        RowMaker {
            cs: slot_col(&spec.s),
            cp: slot_col(&spec.p),
            co: slot_col(&spec.o),
            cg: slot_col(&spec.g),
            cop: slot_col(&spec.op),
            ccommit: col(spec.commit),
            ctime: col(spec.time),
            ckind: col(spec.kind),
            cauthor: col(spec.author),
            cmessage: col(spec.message),
            period: spec
                .periods
                .map_or([None; 4], |p| [p.from, p.to, p.from_unknown, p.to_unknown])
                .map(col),
        }
    }

    /// As [`RowMaker::fill`], for a period.
    fn fill_period(&self, ctx: &Ctx, p: &HistoryPeriod, row: &mut [Id]) -> bool {
        row.fill(Id::UNDEF);
        if !self.fill_quad(ctx, &p.quad, row) {
            return false;
        }
        let [from, to, from_unknown, to_unknown] = self.period;
        let mut bound = |c: Option<usize>, n: Option<u64>| match (c, n) {
            (c, Some(n)) => put(row, c, commit_id(ctx, n)),
            // no value for a variable that is bound elsewhere in the call
            (Some(i), None) => row[i].is_undef(),
            (None, None) => true,
        };
        bound(from, p.from)
            && bound(to, p.to)
            && put(row, from_unknown, Id::from_bool(p.from_unknown))
            && put(row, to_unknown, Id::from_bool(p.to_unknown))
    }

    /// The terms of the quad.
    fn fill_quad(&self, ctx: &Ctx, q: &Quad, row: &mut [Id]) -> bool {
        let s: Term = q.subject.clone().into();
        let g = match &q.graph_name {
            GraphName::DefaultGraph => None,
            GraphName::NamedNode(n) => Some(Term::NamedNode(n.clone())),
            GraphName::BlankNode(b) => Some(Term::BlankNode(b.clone())),
        };
        let ok = put(row, self.cs, ctx.intern_term(&s))
            && put(
                row,
                self.cp,
                ctx.intern_term(&Term::NamedNode(q.predicate.clone())),
            )
            && put(row, self.co, ctx.intern_term(&q.object));
        match (&g, self.cg) {
            (Some(g), _) => ok && put(row, self.cg, ctx.intern_term(g)),
            // the variable is bound to a term elsewhere in the call: no match
            (None, Some(i)) => ok && row[i].is_undef(),
            (None, None) => ok,
        }
    }

    /// Fill `row` with the change, or return `false` when a variable used twice in the
    /// call would get two terms. A term that cannot be interned within the memory budget
    /// leaves its cell unbound and fails the query at its next check.
    pub(super) fn fill(&self, ctx: &Ctx, c: &HistoryChange, row: &mut [Id]) -> bool {
        let plain = |s: &str| ctx.intern_term(&Term::Literal(Literal::new_simple_literal(s)));
        row.fill(Id::UNDEF);
        if !self.fill_quad(ctx, &c.quad, row) {
            return false;
        }
        let op = match c.op {
            DiffOp::Add => "add",
            DiffOp::Remove => "remove",
        };
        let time = ctx.intern_term(&Term::Literal(Literal::new_typed_literal(
            c.commit.timestamp(),
            xsd::DATE_TIME,
        )));
        put(row, self.cop, plain(op))
            && put(row, self.ccommit, commit_id(ctx, c.commit.seq))
            && put(row, self.ctime, time)
            && put(row, self.ckind, plain(c.commit.kind.name()))
            && match &c.commit.author {
                Some(a) => put(row, self.cauthor, plain(a)),
                None => true,
            }
            && match &c.commit.message {
                Some(m) => put(row, self.cmessage, plain(m)),
                None => true,
            }
    }
}

/// The IRI of the default graph in `hist:graph` (for documentation and tests).
pub fn default_graph_iri() -> NamedNode {
    NamedNode::new_unchecked(DEFAULT_GRAPH)
}

//! Plans answered from the predicate patterns ([`crate::patterns`]): `PatternCount`, the
//! predicates of a set of subjects with the number of subjects having each, and
//! `PatternScan`, the pairs of `spk:hasPredicate`.
//!
//! The planner recognizes, at a GROUP BY on `?p` alone, a basic graph pattern with one
//! triple `?s ?p ?o` whose `?p` and `?o` appear in no other triple, and aggregates that
//! count distinct `?s`. The other triples are the input that binds `?s` (none: every
//! subject). The same shape with `?s spk:hasPredicate ?p` also takes `COUNT(?s)` and
//! `COUNT(*)`, which count the input's rows per predicate. The table records which
//! predicates a subject has, not how many triples, so `COUNT(*)` over `?s ?p ?o` is not
//! answered from it.
//!
//! A plan uses the patterns only when the answer is the same as the scan's: the active
//! graph is the default graph (the default table) or the union of the named graphs under
//! the union default graph (the named table, and only when the request reads every
//! graph), the snapshot hides no triples (C12b masks run as before), RDFS on read is off,
//! and the snapshot's delta touches few enough subjects to correct the tables per subject
//! ([`crate::patterns::Correction`]). Otherwise the query runs as before.
//!
//! **Class sets.** When the input is exactly one triple `?s rdf:type <C>`, the counts per
//! predicate of the instances of `C` are sums over the generation's characteristic sets
//! ([`crate::builder::CharSet`]) that hold `C`'s class item, and the plan reads neither the
//! input nor the pattern table (see [`class_sets`]). The sets also count the triples of
//! each predicate, so this form also answers `COUNT(?s)` and `COUNT(*)` over `?s ?p ?o`,
//! which the pattern table cannot. It is used only when the sets are provably exact for
//! the query: the snapshot has no delta, mask, inference or access view, the sets hold
//! every subject and every quad of the generation, the instances of `C` the sets hold
//! equal the class statistics' count, and the query's graphs select every graph that
//! holds a quad. Counts of rows or triples also need all quads in one graph, so that a
//! triple stored in two graphs cannot count twice. Otherwise the plan falls back to the
//! pattern table or the generic operators.

use super::charged::Charged;
use super::ctx::Charge;
use super::ctx::Ctx;
use super::plan::{GraphFilter, PathEnd};
use super::table::{Table, VarId};
use crate::builder::{class_item, item_class};
use crate::error::{Error, Result};
use crate::id::{Id, Tag};
use crate::patterns::{Correction, PairCursor, PatternFile, Scope};
use rustc_hash::FxBuildHasher;
use spargebra::algebra::{AggregateExpression, AggregateFunction, Expression, GraphPattern};
use spargebra::term::{NamedNodePattern, TermPattern, TriplePattern, Variable};
use std::hash::BuildHasher;
use std::sync::Arc;

/// `spk:hasPredicate`: `?s spk:hasPredicate ?p` holds when `?s` is the subject of a
/// triple with predicate `?p` in the active graph.
pub const HAS_PREDICATE: &str = "urn:x-sparkles:hasPredicate";
/// QLever's name for the same property.
pub const QL_HAS_PREDICATE: &str =
    "http://qlever.cs.uni-freiburg.de/builtin-functions/has-predicate";

/// Whether `p` names `spk:hasPredicate` or its QLever synonym.
pub fn is_has_predicate(p: &NamedNodePattern) -> bool {
    matches!(p, NamedNodePattern::NamedNode(n) if n.as_str() == HAS_PREDICATE || n.as_str() == QL_HAS_PREDICATE)
}

/// The patterns a plan reads, with the correction for the snapshot's delta.
#[derive(Clone)]
pub struct PatternUse {
    pub file: Arc<PatternFile>,
    pub scope: Scope,
    pub corr: Arc<Correction>,
}

impl PatternUse {
    pub(super) fn note(&self) -> String {
        let mut s = format!("[predicate patterns, {} table", self.scope.name());
        if !self.corr.is_empty() {
            s.push_str(&format!(
                ", corrected for {} subjects of the delta",
                self.corr.touched.len()
            ));
        }
        s.push(']');
        s
    }
}

/// The patterns for a plan over the graphs `gf` selects, when they give the scan's
/// answer on this snapshot and view.
pub fn usable(ctx: &Ctx, gf: &GraphFilter) -> Option<PatternUse> {
    if !ctx.opt.predicate_patterns
        || ctx.rdfs.is_some()
        || ctx.snap.mask.is_some()
        || ctx.snap.derived_layer().is_some()
    {
        return None;
    }
    let scope = match gf {
        GraphFilter::Default => Scope::Default,
        // the union of the named graphs: only when the request reads every graph
        GraphFilter::Named if ctx.graphs.is_none() => Scope::Named,
        _ => return None,
    };
    let file = ctx.snap.generation.patterns.file.clone()?;
    let table = file.table(scope)?;
    let corr = ctx
        .snap
        .counts
        .pattern_correction(scope, &ctx.snap, |snap| {
            crate::patterns::correction(
                snap,
                table,
                scope,
                crate::patterns::touched_limit(snap),
                &|| ctx.check(),
            )
        })?;
    Some(PatternUse { file, scope, corr })
}

/// What a count of a [`PatternCountSpec`] counts per predicate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Measure {
    /// distinct subjects
    Subjects,
    /// rows of the input whose subject has the predicate
    Rows,
    /// rows of `?s ?p ?o` joined with the input, `COUNT(?s)` and `COUNT(*)` over a
    /// triple pattern: only [`class_sets`] answers it
    Triples,
}

/// Where a [`PatternCountSpec`] reads its counts.
#[derive(Clone)]
pub enum CountSource {
    /// the predicate pattern table, over the input's subjects or every subject
    Patterns(PatternUse),
    /// the characteristic sets holding one class, summed when the plan was made
    ClassSets(Arc<ClassSets>),
}

/// The counts per predicate of the instances of one class, summed from the exact
/// characteristic sets of the generation (see [`class_sets`]).
pub struct ClassSets {
    /// the class
    pub class: u64,
    /// (predicate, subjects, triples), in predicate order, without class items
    pub rows: Vec<(u64, u64, u64)>,
    /// the sets that hold the class
    pub sets: usize,
    /// the instances of the class
    pub subjects: u64,
}

impl PatternCountSpec {
    /// What the result cache keys the count by beside the plan's text, which names the
    /// class by its IRI: the source, the class's id for the class sets, and the measures
    /// in order. The cache renames variable names inside IRIs too, so two classes whose
    /// IRIs differ only where they repeat a variable's name share a text.
    pub(super) fn cache_key(&self) -> String {
        let mut key = match &self.source {
            CountSource::Patterns(u) => format!("patterns {:?}", u.scope),
            CountSource::ClassSets(c) => format!("class sets {:x}", c.class),
        };
        for (_, m) in &self.counts {
            key.push_str(match m {
                Measure::Subjects => " s",
                Measure::Rows => " r",
                Measure::Triples => " t",
            });
        }
        key
    }
}

impl ClassSets {
    fn note(&self) -> String {
        format!(
            "[characteristic sets, {} predicates of {} instances in {} sets, exact]",
            self.rows.len(),
            self.subjects,
            self.sets
        )
    }
}

/// `GROUP BY ?p` with counts over an input binding `?s` and `?s ?p ?o`.
#[derive(Clone)]
pub struct PatternCountSpec {
    pub source: CountSource,
    /// the input's subject variable (child 0), or `None` for every subject
    pub subject: Option<VarId>,
    pub pred: VarId,
    pub counts: Vec<(VarId, Measure)>,
    /// the query's `?s ?p ?o`, for the plan's `patterns`
    pub src: Option<std::sync::Arc<super::exec::PlanPattern>>,
}

/// `spk:hasPredicate` read from the patterns.
#[derive(Clone)]
pub struct PatternScanSpec {
    pub uses: PatternUse,
    pub s: PathEnd,
    pub p: PathEnd,
    /// the query's `?s spk:hasPredicate ?p`, for the plan's `patterns`
    pub src: Option<std::sync::Arc<super::exec::PlanPattern>>,
}

/// The shape of a GROUP BY that the patterns can answer.
pub(super) struct CountShape {
    /// the other triples of the pattern: the input
    pub rest: Vec<TriplePattern>,
    pub s: Variable,
    /// the object variable the rewrite drops, which must not be substituted
    pub o: Option<Variable>,
    pub counts: Vec<(Variable, Measure)>,
    /// the triple the patterns answer, for the plan's `patterns`
    pub triple: TriplePattern,
}

/// Recognize `GROUP BY ?p` over `inner` with `aggregates` as a pattern count.
pub(super) fn count_shape(
    inner: &GraphPattern,
    variables: &[Variable],
    aggregates: &[(Variable, AggregateExpression)],
) -> Option<CountShape> {
    let [p] = variables else { return None };
    let GraphPattern::Bgp { patterns } = inner else {
        return None;
    };
    let names = |t: &TermPattern| -> Option<String> {
        match t {
            TermPattern::Variable(v) => Some(format!("?{}", v.as_str())),
            TermPattern::BlankNode(b) => Some(format!("_:{}", b.as_str())),
            _ => None,
        }
    };
    // a variable or blank node anywhere in a triple, inside triple terms too
    fn in_term(t: &TermPattern, name: &str) -> bool {
        match t {
            TermPattern::Variable(v) => format!("?{}", v.as_str()) == name,
            TermPattern::BlankNode(b) => format!("_:{}", b.as_str()) == name,
            TermPattern::Triple(tp) => in_triple(tp, name),
            _ => false,
        }
    }
    fn in_triple(t: &TriplePattern, name: &str) -> bool {
        in_term(&t.subject, name)
            || in_term(&t.object, name)
            || matches!(&t.predicate, NamedNodePattern::Variable(v) if format!("?{}", v.as_str()) == name)
    }
    let mentions = |t: &TriplePattern, name: &str| in_triple(t, name);
    let pname = format!("?{}", p.as_str());
    let mut found: Option<(usize, Variable, bool)> = None;
    for (i, t) in patterns.iter().enumerate() {
        let TermPattern::Variable(s) = &t.subject else {
            continue;
        };
        let sname = format!("?{}", s.as_str());
        let candidate = match &t.predicate {
            // ?s ?p ?o with ?o fresh, and ?s not ?p
            NamedNodePattern::Variable(v) if v == p && *s != *p => match names(&t.object) {
                Some(o) if o != sname && o != pname => Some((o, false)),
                _ => None,
            },
            pred if is_has_predicate(pred) => match &t.object {
                TermPattern::Variable(v) if v == p && *s != *p => Some((String::new(), true)),
                _ => None,
            },
            _ => None,
        };
        let Some((o, has)) = candidate else { continue };
        if found.is_some() {
            return None;
        }
        // ?p and ?o occur in no other triple
        let elsewhere = patterns
            .iter()
            .enumerate()
            .any(|(j, u)| j != i && (mentions(u, &pname) || (!o.is_empty() && mentions(u, &o))));
        if elsewhere {
            return None;
        }
        found = Some((i, s.clone(), has));
    }
    let (i, s, has) = found?;
    let o = match &patterns[i].object {
        TermPattern::Variable(v) if !has => Some(v.clone()),
        _ => None,
    };
    let mut counts = Vec::new();
    for (out, agg) in aggregates {
        let m = match agg {
            AggregateExpression::FunctionCall {
                name: AggregateFunction::Count,
                expr: Expression::Variable(v),
                distinct,
            } if *v == s => match (distinct, has) {
                (true, _) => Measure::Subjects,
                (false, true) => Measure::Rows,
                (false, false) => Measure::Triples,
            },
            AggregateExpression::CountSolutions { distinct: false } if has => Measure::Rows,
            AggregateExpression::CountSolutions { distinct: false } => Measure::Triples,
            _ => return None,
        };
        counts.push((out.clone(), m));
    }
    let rest: Vec<TriplePattern> = patterns
        .iter()
        .enumerate()
        .filter(|(j, _)| *j != i)
        .map(|(_, t)| t.clone())
        .collect();
    // an input that does not name ?s would be a cross product
    if !rest.is_empty() {
        let sname = format!("?{}", s.as_str());
        if !rest.iter().any(|t| mentions(t, &sname)) {
            return None;
        }
    }
    Some(CountShape {
        rest,
        s,
        o,
        counts,
        triple: patterns[i].clone(),
    })
}

/// (predicate, count), in predicate order.
type PerPredicate = Vec<(u64, u64)>;

fn count_id(n: u64) -> Id {
    Id::from_i64(n.min(i64::MAX as u64) as i64).unwrap_or(Id::UNDEF)
}

/// Run a [`PatternCountSpec`] over `input` (its child's table, when it has one). The
/// table's columns follow `vars`: the predicate, then the counts. Also returns the
/// EXPLAIN note.
pub(super) fn run_count(
    ctx: &Ctx,
    spec: &PatternCountSpec,
    input: Option<&Table>,
    vars: &[VarId],
) -> Result<(Table, String)> {
    let u = match &spec.source {
        CountSource::Patterns(u) => u,
        CountSource::ClassSets(c) => return Ok((class_table(ctx, spec, c, vars)?, c.note())),
    };
    if spec.counts.iter().any(|c| c.1 == Measure::Triples) {
        return Err(crate::error::Error::Corrupt(
            "a pattern table count of triples".into(),
        ));
    }
    let table = u
        .file
        .table(u.scope)
        .ok_or_else(|| crate::error::Error::Corrupt("pattern table missing".into()))?;
    let check = || ctx.check();
    // per predicate: (distinct subjects, rows)
    let (subjects, rows): (PerPredicate, Option<PerPredicate>) = match (input, spec.subject) {
        (Some(t), Some(s)) => {
            let col = t.col_of(s).map(|c| &t.cols[c]);
            let mut ids: Vec<u64> = col
                .map(|c| {
                    c.iter()
                        .filter(|id| **id != Id::UNDEF)
                        .map(|id| id.0)
                        .collect()
                })
                .unwrap_or_default();
            ids.sort_unstable();
            let mut weighted: Vec<(u64, u64)> = Vec::new();
            for id in ids {
                match weighted.last_mut() {
                    Some((x, n)) if *x == id => *n += 1,
                    _ => weighted.push((id, 1)),
                }
            }
            let need_rows = spec.counts.iter().any(|c| c.1 == Measure::Rows);
            let distinct: Vec<(u64, u64)> = weighted.iter().map(|&(s, _)| (s, 1)).collect();
            let subj = crate::patterns::count_subjects(table, &u.corr, &distinct, &check)?;
            let rows = if need_rows {
                Some(crate::patterns::count_subjects(
                    table, &u.corr, &weighted, &check,
                )?)
            } else {
                None
            };
            (subj, rows)
        }
        _ => {
            let all = crate::patterns::count_all(table, &u.corr)?;
            (all.clone(), Some(all))
        }
    };
    let mut out = Table::new(vars.to_vec());
    let rows_of: rustc_hash::FxHashMap<u64, u64> =
        rows.map(|r| r.into_iter().collect()).unwrap_or_default();
    let mut row = vec![Id::UNDEF; vars.len()];
    for (p, n) in &subjects {
        row[0] = Id(*p);
        for (i, (_, m)) in spec.counts.iter().enumerate() {
            row[1 + i] = count_id(match m {
                Measure::Subjects => *n,
                Measure::Rows => rows_of.get(p).copied().unwrap_or(0),
                // refused above
                Measure::Triples => 0,
            });
        }
        out.push_row(&row);
    }
    Ok((out, u.note()))
}

/// The table of a [`CountSource::ClassSets`] count: the sums the plan holds. The input
/// `?s rdf:type <C>` has one row per instance, so its rows per predicate are the
/// instances having it.
fn class_table(ctx: &Ctx, spec: &PatternCountSpec, c: &ClassSets, vars: &[VarId]) -> Result<Table> {
    ctx.check()?;
    ctx.check_output(c.rows.len(), vars.len())?;
    let mut out = Table::new(vars.to_vec());
    let mut row = vec![Id::UNDEF; vars.len()];
    for &(p, subjects, triples) in &c.rows {
        row[0] = Id(p);
        for (i, (_, m)) in spec.counts.iter().enumerate() {
            row[1 + i] = count_id(match m {
                Measure::Subjects | Measure::Rows => subjects,
                Measure::Triples => triples,
            });
        }
        out.push_row(&row);
    }
    Ok(out)
}

/// The most characteristic sets of the generation per instance of a class that the class
/// sets are read for: finding the sets of a class costs a binary search of each set, about
/// as much as a few steps of an index, and the generic plan reads a row per instance.
const SETS_PER_INSTANCE: u64 = 16;

/// The counts per predicate of the instances of `class` from the generation's
/// characteristic sets, when they are exactly the answer of `?s rdf:type <class> . ?s ?p
/// ?o` over the graphs `gf` selects on this snapshot and view, with the `counts` asked.
/// `None` sends the query to the pattern table or the generic operators.
pub fn class_sets(
    ctx: &Ctx,
    gf: &GraphFilter,
    class: Id,
    counts: &[Measure],
) -> Result<Option<ClassSets>> {
    let snap = &ctx.snap;
    // the sets count the base generation as it is stored, before any delta, mask,
    // inference or access restriction
    if !ctx.opt.charset_answers
        || ctx.rdfs.is_some()
        || ctx.reasoning.is_some()
        || ctx.local_facts
        || ctx.graphs.is_some()
        || snap.mask.is_some()
        || snap.historical
        || snap.derived_layer().is_some()
        || !snap.delta.is_empty()
    {
        return Ok(None);
    }
    if class.tag() != Tag::Vocab {
        return Ok(None);
    }
    let Some(item) = class_item(class.0) else {
        return Ok(None);
    };
    let generation = &snap.generation;
    let stats = &generation.stats;
    let quads = generation.meta.quads;
    // every subject in a kept set: none in the remainder
    if stats.charset_others != 0
        || stats
            .correlations
            .get()
            .is_some_and(|c| c.subject_rest.n != 0)
        || stats.quads != quads
    {
        return Ok(None);
    }
    // the graphs that hold quads, all of them selected
    let mut graphs = 0usize;
    let mut graph_quads = 0u64;
    for &(g, n) in &stats.graphs {
        if n == 0 {
            continue;
        }
        if !gf.accepts(g) {
            return Ok(None);
        }
        graphs += 1;
        graph_quads = graph_quads.saturating_add(n);
    }
    if graph_quads != quads {
        return Ok(None);
    }
    // a triple in two graphs is one solution of a union but two quads of the sets
    if graphs > 1 && counts.iter().any(|m| *m != Measure::Subjects) {
        return Ok(None);
    }
    if !super::charsets::subject_sets_cover(generation) {
        return Ok(None);
    }
    let Some(instances) = super::charsets::class_instances(generation, class.0) else {
        return Ok(None);
    };
    // Finding the sets of the class reads each set once, by a binary search for the class
    // item. The generic plan reads at least one row of the input per instance, so a class
    // with few instances among many sets is planned generically. The predicates of the
    // sets that hold the class are read up to the first class item, and each of those
    // sets' subjects has every one of them, which the generic plan reads too.
    if stats.charsets.len() as u64 > instances.saturating_mul(SETS_PER_INSTANCE) {
        return Ok(None);
    }
    let hash = |p: u64| FxBuildHasher.hash_one(p);
    // The counts per predicate, summed in a table charged by its allocation, so a class
    // spread over many sets holds one entry per predicate and not one per set and
    // predicate. A budget that cannot hold it sends the query to the generic operators.
    let mut sums: Charged<hashbrown::HashTable<(u64, u64, u64)>, Charge<'_>> =
        match Charged::empty(ctx.charge(0)?) {
            Ok(t) => t,
            Err(Error::BudgetExceeded(_)) => return Ok(None),
            Err(e) => return Err(e),
        };
    let mut of_class = 0u64;
    let mut sets = 0usize;
    for (i, set) in stats.charsets.iter().enumerate() {
        if i % 1024 == 0 {
            ctx.check()?;
        }
        if set.preds.binary_search(&item).is_err() {
            continue;
        }
        of_class = of_class.saturating_add(set.subjects);
        sets += 1;
        for (&p, &t) in set.preds.iter().zip(&set.triples) {
            // class items sort after every predicate
            if item_class(p).is_some() {
                break;
            }
            if let Some(e) = sums.find_mut(hash(p), |e| e.0 == p) {
                e.1 = e.1.saturating_add(set.subjects);
                e.2 = e.2.saturating_add(t);
                continue;
            }
            match sums.reserve(1, |e| hash(e.0)) {
                Ok(()) => {}
                Err(Error::BudgetExceeded(_)) => return Ok(None),
                Err(e) => return Err(e),
            }
            sums.insert_reserved(hash(p), (p, set.subjects, t), |e| hash(e.0));
        }
    }
    // the sets hold every instance of the class
    if of_class != instances || instances == 0 {
        return Ok(None);
    }
    // The plan keeps the sums: they are admitted before they are allocated, while the
    // table is still held, and the plan's layout charges them from then on.
    let n = sums.len();
    let _rows = match ctx
        .charge((n as u64).saturating_mul(std::mem::size_of::<(u64, u64, u64)>() as u64))
    {
        Ok(c) => c,
        Err(Error::BudgetExceeded(_)) => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut rows: Vec<(u64, u64, u64)> = Vec::with_capacity(n);
    rows.extend(sums.iter().copied());
    drop(sums);
    rows.sort_unstable_by_key(|r| r.0);
    Ok(Some(ClassSets {
        class: class.0,
        rows,
        sets,
        subjects: instances,
    }))
}

/// Read the next rows of a [`PatternScanSpec`] into `out`, whose columns follow its
/// variables, until `out` has `max` rows or the scan ends, and return whether it ended.
/// `reader` keeps the scan's place between calls: a constant subject reads its
/// predicates on the first call and hands them out from there, and a variable subject
/// reads the table's pairs a block of subjects at a time. The eager executor reads every
/// row in one call, and the cursor a batch at a time. `account` sets the charge of the
/// reader's decoded storage, which the reader charges as it grows and before it decodes
/// a block, and to 0 once it has read every row.
pub(super) fn fill_scan(
    ctx: &Ctx,
    spec: &PatternScanSpec,
    reader: &mut PairCursor,
    out: &mut Table,
    max: usize,
    account: &mut dyn FnMut(u64) -> Result<()>,
) -> Result<bool> {
    let u = &spec.uses;
    let table = u
        .file
        .table(u.scope)
        .ok_or_else(|| crate::error::Error::Corrupt("pattern table missing".into()))?;
    let sc = match spec.s {
        PathEnd::Var(v) => out.col_of(v),
        PathEnd::Const(_) => None,
    };
    let pc = match spec.p {
        PathEnd::Var(v) => out.col_of(v),
        PathEnd::Const(_) => None,
    };
    let width = out.width();
    let want = max.saturating_sub(out.len());
    if want == 0 {
        // a LIMIT of no rows reads no pattern
        return Ok(reader.done());
    }
    let mut row = vec![Id::UNDEF; width];
    let mut push = |s: u64, p: u64| -> Result<()> {
        // the columns double as they fill: admit the next size's bytes before they grow,
        // and the rows there are against the row limits
        let n = out.len();
        if n >= 4096 && n.is_power_of_two() {
            ctx.check()?;
            ctx.check_output_rows(n)?;
            ctx.check_output_bytes(n.saturating_mul(2), width)?;
        }
        if let Some(c) = sc {
            row[c] = Id(s);
        }
        if let Some(c) = pc {
            row[c] = Id(p);
        }
        out.push_row(&row);
        Ok(())
    };
    match spec.s {
        PathEnd::Const(s) => {
            reader.fill_subject(table, &u.corr, s.0, want, account, &mut push)?;
        }
        PathEnd::Var(_) => {
            reader.fill(table, &u.corr, want, &|| ctx.check(), account, &mut push)?;
        }
    }
    // the rows since the last power of two
    ctx.check_output(out.len(), out.width())?;
    Ok(reader.done())
}

/// The reader of a [`PatternScanSpec`], for [`fill_scan`].
pub(super) fn scan_reader(spec: &PatternScanSpec) -> PairCursor {
    PairCursor::new(match spec.p {
        PathEnd::Const(c) => Some(c.0),
        PathEnd::Var(_) => None,
    })
}

/// Run a [`PatternScanSpec`] whole: its variables' columns follow `vars`. Also returns
/// the EXPLAIN note.
pub(super) fn run_scan(
    ctx: &Ctx,
    spec: &PatternScanSpec,
    vars: &[VarId],
) -> Result<(Table, String)> {
    let mut out = Table::new(vars.to_vec());
    let mut reader = scan_reader(spec);
    let held = ctx.charge(0)?;
    fill_scan(ctx, spec, &mut reader, &mut out, usize::MAX, &mut |bytes| {
        held.resize(bytes)
    })?;
    Ok((out, spec.uses.note()))
}

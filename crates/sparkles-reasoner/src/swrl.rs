//! Compile the asserted SWRL program of the resolved input graphs. Only the
//! rule subgraph enters the OWL reader. ABox facts stay in the indexed base.
use crate::budget::{Budget, Held};
use crate::facts::{Base, Memo};
use crate::predicate_components::{push_charged, set_insert_charged};
use crate::terms::{Kind, Terms};
use crate::{BuiltinCall, Clause, Direction, Node, ReasonOptions, Rule, TriplePattern};
use anyhow::{Context, Result, bail, ensure};
use oxrdf::{NamedNode, Term, Triple};
use rustc_hash::{FxHashMap, FxHashSet};
use sparkles_owl::model::{
    ClassExpression, DataRange, DlSafeRule, Individual, ObjectPropertyExpression, SwrlAtom as Atom,
    SwrlDArg, SwrlIArg,
};
use sparkles_owl::{classify, read, vocab as v};
use std::cell::RefCell;
use std::sync::Arc;

/// Static incremental programs cannot maintain a closure when either
/// endpoint of the update contains a rule in the resolved input union.
/// Removed triples can have local IDs after a dictionary change.
pub(crate) fn program_in_update(
    base: &Base,
    terms: &Terms,
    removed: &[[u64; 3]],
    opts: &ReasonOptions,
) -> Result<bool> {
    let lookup = |iri| terms.lookup_id(&Term::NamedNode(NamedNode::new_unchecked(iri)));
    let (Some(imp), Some(ty)) = (lookup(v::SWRL_IMP), lookup(v::RDF_TYPE)) else {
        return Ok(false);
    };
    for &[_, p, o] in removed {
        crate::check_run_controls(opts)?;
        if p == ty && o == imp {
            return Ok(true);
        }
    }
    Ok(!base.for_each_metered(
        None,
        Some(ty),
        Some(imp),
        &mut |_| crate::check_run_controls(opts),
        |_| false,
    )?)
}

/// Both compilation and protected reads walk this exact RDF projection.
/// An RDF list cell, atom argument or variable declaration may live in a
/// different input graph from its Imp. Stop at the first invisible source.
pub(crate) fn visit_sources(
    base: &Base,
    terms: &Terms,
    budget: &Arc<Budget>,
    check: &dyn Fn() -> Result<()>,
    mut visit: impl FnMut([u64; 3], &str, Term, &mut Held) -> Result<bool>,
) -> Result<bool> {
    check()?;
    let Some(imp) = base.snap.lookup_iri(v::SWRL_IMP) else {
        return Ok(true);
    };
    let Some(ty) = base.snap.lookup_iri(v::RDF_TYPE) else {
        return Ok(true);
    };
    let mut scratch = Held::new(budget);
    let mut seen = FxHashSet::default();
    let mut pending = Vec::new();
    let mut memo = Memo::default();
    let mut batch = [[0; 3]; 32];
    let mut roots = base.cursor(None, Some(ty.0), Some(imp.0));
    loop {
        let n =
            base.next_batch_metered(&mut memo, &mut roots, &mut |_| check(), &mut batch, |_| {
                true
            })?;
        if n == 0 {
            break;
        }
        for &[s, _, _] in &batch[..n] {
            if set_insert_charged(&mut seen, s, &mut scratch)? {
                push_charged(&mut pending, s, &mut scratch)?;
            }
        }
    }
    if pending.is_empty() {
        return Ok(true);
    }
    // Follow structural arcs only. In particular a variable or individual
    // argument needs only its Variable declaration, never its ABox.
    let predicates = [
        v::RDF_TYPE,
        v::SWRL_BODY,
        v::SWRL_HEAD,
        v::RDF_FIRST,
        v::RDF_REST,
        v::SWRL_ARGUMENTS,
        v::SWRL_ARGUMENT1,
        v::SWRL_ARGUMENT2,
        v::SWRL_CLASS_PREDICATE,
        v::SWRL_PROPERTY_PREDICATE,
        v::SWRL_BUILTIN,
        v::SWRL_DATA_RANGE,
        v::OWL_INVERSE_OF,
    ]
    .map(|p| (base.snap.lookup_iri(p).map(|id| id.0), p));
    let nil = base.snap.lookup_iri(v::RDF_NIL).map(|id| id.0);
    let variable = base.snap.lookup_iri(v::SWRL_VARIABLE).map(|id| id.0);
    let mut declarations = FxHashSet::default();
    while let Some(s) = pending.pop() {
        check()?;
        let mut cursor = base.cursor(Some(s), None, None);
        loop {
            let n = base.next_batch_metered(
                &mut memo,
                &mut cursor,
                &mut |_| check(),
                &mut batch,
                |t| predicates.iter().any(|(id, _)| *id == Some(t[1])),
            )?;
            if n == 0 {
                break;
            }
            for &[subject, predicate, object] in &batch[..n] {
                check()?;
                let p = predicates
                    .iter()
                    .find(|(id, _)| *id == Some(predicate))
                    .unwrap()
                    .1;
                let (o, mut credit) = terms.term_admitted(object, budget)?;
                let o = o.context("missing SWRL term")?;
                if p == v::RDF_TYPE
                    && !matches!(&o, Term::NamedNode(n) if n.as_str().starts_with(v::SWRL))
                {
                    continue;
                }
                if !visit([subject, predicate, object], p, o, &mut credit)? {
                    return Ok(false);
                }
                let follow = match p {
                    v::SWRL_BODY | v::SWRL_HEAD | v::RDF_REST | v::SWRL_ARGUMENTS => true,
                    v::RDF_FIRST => matches!(terms.kind(object), Kind::Iri | Kind::BNode),
                    v::SWRL_PROPERTY_PREDICATE => terms.kind(object) == Kind::BNode,
                    _ => false,
                };
                if follow
                    && Some(object) != nil
                    && set_insert_charged(&mut seen, object, &mut scratch)?
                {
                    push_charged(&mut pending, object, &mut scratch)?;
                }
                if matches!(p, v::SWRL_ARGUMENT1 | v::SWRL_ARGUMENT2)
                    && terms.kind(object) == Kind::Iri
                {
                    set_insert_charged(&mut declarations, object, &mut scratch)?;
                }
            }
        }
    }
    for id in declarations {
        check()?;
        if seen.contains(&id) {
            continue;
        }
        if let Some(var) = variable
            && !base
                .for_each_metered(Some(id), Some(ty.0), Some(var), &mut |_| check(), |_| false)?
        {
            let mut credit = Held::try_new_exact(budget, v::SWRL_VARIABLE.len())?;
            if !visit(
                [id, ty.0, var],
                v::RDF_TYPE,
                Term::NamedNode(NamedNode::new_unchecked(v::SWRL_VARIABLE)),
                &mut credit,
            )? {
                return Ok(false);
            }
        }
    }
    base.add_scans(memo.scans);
    Ok(true)
}

pub(crate) fn read_rules(
    base: &Base,
    terms: &Terms,
    budget: &Arc<Budget>,
    check: &dyn Fn() -> Result<()>,
) -> Result<(Vec<Rule>, Held)> {
    check()?;
    let mut held = Held::new(budget);
    let mut rules = Vec::new();
    let mut scratch = Held::new(budget);
    let mut triples = Vec::new();
    visit_sources(
        base,
        terms,
        budget,
        check,
        |[s, _, _], p, object, credit| {
            let (subject, mut subject_credit) = terms.term_admitted(s, budget)?;
            let subject = subject
                .context("missing SWRL subject")?
                .try_into()
                .map_err(|_| anyhow::anyhow!("invalid SWRL subject"))?;
            scratch.try_merge(credit)?;
            scratch.try_merge(&mut subject_credit)?;
            scratch.try_grow(p.len())?;
            push_charged(
                &mut triples,
                Triple {
                    subject,
                    predicate: NamedNode::new_unchecked(p),
                    object,
                },
                &mut scratch,
            )?;
            Ok(true)
        },
    )?;
    if triples.is_empty() {
        return Ok((rules, held));
    }
    let failure = RefCell::new(None);
    let scratch = RefCell::new(scratch);
    let parsed = read::swrl_admitted(&triples, &|bytes| {
        if let Err(e) = check().and_then(|()| Ok(scratch.borrow_mut().try_grow(bytes)?)) {
            failure.replace(Some(e));
            return false;
        }
        true
    });
    if let Some(e) = failure.into_inner() {
        return Err(e);
    }
    let parsed = parsed
        .context("SWRL reader budget exhausted")?
        .map_err(anyhow::Error::msg)?;
    ensure!(!parsed.is_empty(), "SWRL reader found no complete rule");
    for rule in &parsed {
        check()?;
        let r = translate(rule, rules.len(), &mut held, check)?;
        push_charged(&mut rules, r, &mut held)?;
    }
    Ok((rules, held))
}

fn iri(s: &str) -> Node {
    Node::Const(NamedNode::new_unchecked(s).into())
}

fn individual(a: &SwrlIArg) -> Node {
    match a {
        SwrlIArg::Variable(x) => Node::Var(x.as_str().into()),
        SwrlIArg::Individual(Individual::Named(x)) => iri(x.as_str()),
        SwrlIArg::Individual(Individual::Anonymous(_)) => unreachable!("checked DL-safety"),
    }
}

fn data(a: &SwrlDArg) -> Node {
    match a {
        SwrlDArg::Variable(x) => Node::Var(x.as_str().into()),
        SwrlDArg::Literal(x) => Node::Const(x.0.clone().into()),
    }
}

fn call(name: &str, args: Vec<Node>) -> Clause {
    Clause::Builtin(BuiltinCall {
        name: name.into(),
        args,
    })
}

fn triple(subject: Node, predicate: &str, object: Node) -> Clause {
    Clause::Triple(TriplePattern {
        subject,
        predicate: iri(predicate),
        object,
    })
}

// The RL program deliberately omits reflexive sameAs triples. A body
// equality joins two positions on one variable (or fixes it to a name).
// Congruence supplies all other names for a matching individual. Distinct
// constants still require evidence of equality.
fn representative<'a>(
    mut arg: &'a SwrlIArg,
    aliases: &FxHashMap<&'a SwrlIArg, &'a SwrlIArg>,
    check: &dyn Fn() -> Result<()>,
) -> Result<&'a SwrlIArg> {
    while let Some(parent) = aliases.get(arg) {
        check()?;
        arg = parent;
    }
    Ok(arg)
}

pub(crate) const RULE_PREFIX: &str = "swrl-";

fn translate(
    rule: &DlSafeRule,
    index: usize,
    held: &mut Held,
    check: &dyn Fn() -> Result<()>,
) -> Result<Rule> {
    ensure!(
        !rule.head.is_empty(),
        "SWRL denial has no materializable head"
    );
    let mut aliases = FxHashMap::default();
    for atom in &rule.body {
        check()?;
        if let Atom::SameIndividualAtom(x, y) = atom {
            let x = representative(x, &aliases, check)?;
            let y = representative(y, &aliases, check)?;
            if x == y {
                continue;
            }
            held.try_grow(128)?;
            if matches!(x, SwrlIArg::Variable(_)) {
                aliases.insert(x, y);
            } else if matches!(y, SwrlIArg::Variable(_)) {
                aliases.insert(y, x);
            }
        }
    }
    let mut body = Vec::new();
    let mut head = Vec::new();
    let mut guards = Vec::new();
    let mut named = FxHashSet::default();
    let mut bound = FxHashSet::default();
    let mut pending = Vec::new();
    for (in_body, atoms) in [(true, &rule.body), (false, &rule.head)] {
        for atom in atoms {
            check()?;
            // Space for a pattern, its guards, variable sets and their
            // geometric growth. Names and literal payloads are additional.
            held.try_grow(16 * size_of::<Clause>())?;
            let mut guard = |a: &SwrlIArg| -> Result<Node> {
                let a = representative(a, &aliases, check)?;
                let name = match a {
                    SwrlIArg::Variable(x) => x.as_str(),
                    SwrlIArg::Individual(Individual::Named(x)) => x.as_str(),
                    _ => bail!("anonymous individual in SWRL rule"),
                };
                held.try_grow(name.len().checked_mul(3).context("SWRL name overflow")?)?;
                if in_body && matches!(a, SwrlIArg::Variable(_)) && named.insert(name.to_owned()) {
                    guards.push(call("swrlNamed", vec![individual(a)]));
                }
                Ok(individual(a))
            };
            let clause = match atom {
                Atom::ClassAtom(ClassExpression::Class(c), x) => {
                    let x = guard(x)?;
                    held.try_grow(c.as_str().len())?;
                    triple(x, v::RDF_TYPE, iri(c.as_str()))
                }
                Atom::ObjectPropertyAtom(p, x, y) => {
                    let (mut a, mut b) = (guard(x)?, guard(y)?);
                    if matches!(p, ObjectPropertyExpression::InverseOf(_)) {
                        std::mem::swap(&mut a, &mut b)
                    }
                    held.try_grow(p.named().as_str().len())?;
                    triple(a, p.named().as_str(), b)
                }
                Atom::DifferentIndividualsAtom(x, y) => {
                    triple(guard(x)?, v::OWL_DIFFERENT_FROM, guard(y)?)
                }
                Atom::SameIndividualAtom(x, y) => {
                    if in_body
                        && representative(x, &aliases, check)?
                            == representative(y, &aliases, check)?
                    {
                        continue;
                    }
                    triple(guard(x)?, v::OWL_SAME_AS, guard(y)?)
                }
                Atom::DataPropertyAtom(p, x, y) => {
                    let x = guard(x)?;
                    held.try_grow(p.as_str().len())?;
                    charge_data(y, held)?;
                    let mut value = data(y);
                    if in_body {
                        // Match constants and repeated variables by OWL value,
                        // not by RDF spelling or SPARQL numeric promotion.
                        if !matches!(y, SwrlDArg::Variable(v) if bound.insert(v.as_str())) {
                            let slot = Node::Var(format!("!data{}", body.len()));
                            guards.push(call("swrlValue", vec![slot.clone(), value]));
                            value = slot;
                        }
                        guards.push(call("isLiteral", vec![value.clone()]));
                    }
                    triple(x, p.as_str(), value)
                }
                Atom::DataRangeAtom(DataRange::Datatype(dt), x) if in_body => {
                    held.try_grow(dt.as_str().len())?;
                    charge_data(x, held)?;
                    guards.push(call("isDType", vec![data(x), iri(dt.as_str())]));
                    continue;
                }
                Atom::BuiltInAtom(bi, args) if in_body => {
                    let binds =
                        classify::swrl_binds_first(bi.as_str(), args.len()).with_context(|| {
                            format!("unsupported SWRL built-in {bi} or wrong arity")
                        })?;
                    ensure!(args.len() <= 128, "SWRL built-in argument limit exceeded");
                    held.try_grow(bi.as_str().len())?;
                    for arg in args {
                        check()?;
                        charge_data(arg, held)?;
                    }
                    pending.push((bi, args, binds));
                    continue;
                }
                _ => bail!("unsupported SWRL class expression, data range or head atom"),
            };
            if in_body {
                body.push(clause)
            } else {
                head.push(clause)
            }
        }
    }
    for atom in &rule.body {
        check()?;
        if let Atom::SameIndividualAtom(x, _) = atom
            && let SwrlIArg::Variable(x) = representative(x, &aliases, check)?
        {
            ensure!(
                named.contains(x.as_str()),
                "SWRL equality requires an individual binding"
            );
        }
    }
    // SWRL bodies are unordered. A producing call may follow its consumer.
    while !pending.is_empty() {
        let mut progress = false;
        for i in (0..pending.len()).rev() {
            check()?;
            let (bi, args, binds) = pending[i];
            if args[usize::from(binds)..]
                .iter()
                .any(|a| matches!(a, SwrlDArg::Variable(x) if !bound.contains(x.as_str())))
            {
                continue;
            }
            // An existing output is an input to a value comparison.
            // Otherwise the planner may run the function first and join
            // its RDF spelling against the data property by term ID.
            let produces =
                binds && matches!(&args[0], SwrlDArg::Variable(x) if bound.insert(x.as_str()));
            let mut nodes = Vec::with_capacity(args.len() + 1);
            nodes.push(iri(bi.as_str()));
            nodes.extend(args.iter().map(data));
            body.push(call(
                if produces { "swrlFunction" } else { "swrlTest" },
                nodes,
            ));
            pending.swap_remove(i);
            progress = true;
        }
        ensure!(progress, "unbound SWRL built-in input");
    }
    for atom in &rule.body {
        check()?;
        if let Atom::DataRangeAtom(_, SwrlDArg::Variable(x)) = atom {
            ensure!(
                bound.contains(x.as_str()),
                "SWRL data range requires a concrete binding"
            );
        }
    }
    body.extend(guards);
    ensure!(
        body.len() <= 256,
        "SWRL rule exceeds the forward join limit"
    );
    Ok(Rule {
        name: Some(format!("{RULE_PREFIX}{index}")),
        body,
        head,
        direction: Direction::Forward,
        line: 0,
        include: None,
        datalog: false,
        existentials: Vec::new(),
    })
}

fn charge_data(a: &SwrlDArg, held: &mut Held) -> Result<()> {
    let bytes = match a {
        SwrlDArg::Variable(v) => v.as_str().len(),
        SwrlDArg::Literal(l) => {
            l.0.value()
                .len()
                .checked_add(l.0.datatype().as_str().len())
                .and_then(|n| n.checked_add(l.0.language().map_or(0, str::len)))
                .context("SWRL literal overflow")?
        }
    };
    held.try_grow(
        bytes
            .checked_add(2 * size_of::<Node>())
            .and_then(|n| n.checked_mul(2))
            .context("SWRL data argument overflow")?,
    )?;
    Ok(())
}

pub(crate) enum Outcome {
    Test(bool),
    Bind(u64),
}

/// SWRL calls retain their RDF argument order. The first slot holds the
/// built-in IRI and slot one is the possible output.
pub(crate) fn evaluate(
    ev: &crate::engine::Eval<'_>,
    slots: &[crate::engine::Slot],
    binding: &[u64],
    produces: bool,
) -> Result<Outcome> {
    use classify::SwrlResult;
    let terms = ev.terms;
    let budget = terms.budget();
    let mut held = Held::try_new(
        &budget,
        slots
            .len()
            .checked_mul(size_of::<Option<sparkles_owl::Literal>>())
            .context("SWRL argument overflow")?,
    )?;
    let (name, _name_held) = terms.term_admitted(ev.val(slots[0], binding), &budget)?;
    let Some(Term::NamedNode(name)) = name else {
        bail!("invalid SWRL built-in IRI")
    };
    let mut args = Vec::with_capacity(slots.len() - 1);
    for (i, &slot) in slots[1..].iter().enumerate() {
        ev.check_builtin()?;
        // Demand can bind a producer's output through its magic predicate.
        // Compute the same RDF term as materialization and let
        // bind_term_and_continue check that binding by exact term identity.
        // A result already bound in the source rule remains a value test.
        if produces && i == 0 {
            args.push(None);
            continue;
        }
        let id = ev.val(slot, binding);
        if id == 0 {
            args.push(None);
            continue;
        }
        let (value, mut credit) = terms.term_admitted(id, &budget)?;
        let Some(Term::Literal(l)) = value else {
            return Ok(Outcome::Test(false));
        };
        held.try_merge(&mut credit)?;
        args.push(Some(sparkles_owl::Literal(l)));
    }
    let scratch = RefCell::new(Held::new(&budget));
    let failure = RefCell::new(None);
    let limits = ev.swrl_limits();
    let answer = classify::swrl_evaluate(name.as_str(), &args, &limits, &|peak| {
        if let Err(e) = ev
            .check_builtin()
            .and_then(|()| Ok(scratch.borrow_mut().try_set(peak)?))
        {
            failure.replace(Some(e));
            return false;
        }
        true
    });
    if let Some(e) = failure.into_inner() {
        return Err(e);
    }
    ev.check_builtin()?;
    let result = answer?.context("SWRL built-in work limit exceeded")?;
    // Intern the output before the classifier's scratch credit drops.
    match result {
        SwrlResult::True => Ok(Outcome::Test(true)),
        SwrlResult::False => Ok(Outcome::Test(false)),
        SwrlResult::BindFirst(l) => Ok(Outcome::Bind(terms.try_id_for(&Term::Literal(l.0))?)),
        SwrlResult::Unknown | SwrlResult::Defer => {
            bail!("undecidable or unbound SWRL built-in {name}")
        }
    }
}

pub(crate) fn same_value(terms: &Terms, x: u64, y: u64) -> Result<bool> {
    let budget = terms.budget();
    let (x, _x_held) = terms.term_admitted(x, &budget)?;
    let (y, _y_held) = terms.term_admitted(y, &budget)?;
    let (Some(Term::Literal(x)), Some(Term::Literal(y))) = (x, y) else {
        return Ok(false);
    };
    let bytes = crate::datavalue::canonical_scratch(&x)
        .checked_add(crate::datavalue::canonical_scratch(&y))
        .context("SWRL value comparison overflow")?;
    let _scratch = Held::try_new(&budget, bytes)?;
    crate::datavalue::same_value(&x, &y).context("undecidable SWRL literal equality")
}

#[cfg(test)]
mod tests {
    use super::*;
    use sparkles_core::id::Id;
    use sparkles_core::io::{RdfFormat, Source};
    use sparkles_core::store::Store;
    use std::cell::Cell;

    #[test]
    fn swrl_projection_releases_scratch_on_interrupt_and_refusal() {
        let store = Store::in_memory(Default::default());
        let text = r#"
            @prefix : <urn:example:> .
            @prefix s: <http://www.w3.org/2003/11/swrl#> .
            :x a s:Variable .
            [] a s:Imp ;
               s:body ( [ a s:ClassAtom ; s:classPredicate :A ; s:argument1 :x ] ) ;
               s:head ( [ a s:ClassAtom ; s:classPredicate :B ; s:argument1 :x ] ) .
        "#;
        store
            .load(&[Source::from_bytes(
                text.as_bytes().to_vec(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let base = Base::new(store.snapshot(), &[Id::DEFAULT_GRAPH]).unwrap();
        let budget = Budget::new(None);
        let terms = Terms::new_in(store.snapshot(), &budget).unwrap();
        let before = budget.used();
        let calls = Cell::new(0);
        let check = || {
            calls.set(calls.get() + 1);
            ensure!(calls.get() < 20, "cancelled inside projection");
            Ok(())
        };
        let err = read_rules(&base, &terms, &budget, &check).err().unwrap();
        assert!(err.to_string().contains("cancelled inside projection"));
        assert_eq!(budget.used(), before);
        let small = Budget::new(Some(4096));
        assert!(read_rules(&base, &terms, &small, &|| Ok(())).is_err());
        assert_eq!(small.used(), 0);
        let (rules, held) = read_rules(&base, &terms, &budget, &|| Ok(())).unwrap();
        assert_eq!(rules.len(), 1);
        assert!(held.bytes() > 0);
        drop((rules, held));
        assert_eq!(budget.used(), before);
    }

    #[test]
    fn swrl_data_range_refuses_a_large_stored_literal_before_decode() {
        use crate::budget::{BudgetFailure, WorkingWarnings};
        use crate::engine::{self, Eval, Mode};
        use crate::graph::Graph;
        use std::sync::atomic::AtomicBool;

        let store = Store::in_memory(Default::default());
        let text = format!(
            r#"
            @prefix : <urn:example:> .
            @prefix s: <http://www.w3.org/2003/11/swrl#> .
            :v a s:Variable .
            :item :data "{}" .
            [] a s:Imp ;
               s:body ( [ a s:DatavaluedPropertyAtom ; s:propertyPredicate :data ; s:argument1 :item ; s:argument2 :v ]
                        [ a s:DataRangeAtom ; s:dataRange <http://www.w3.org/2001/XMLSchema#string> ; s:argument1 :v ] ) ;
               s:head ( [ a s:ClassAtom ; s:classPredicate :Hit ; s:argument1 :item ] ) .
        "#,
            "x".repeat(512 * 1024)
        );
        store
            .load(&[Source::from_bytes(
                text.into_bytes(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let base = Arc::new(Base::new(store.snapshot(), &[Id::DEFAULT_GRAPH]).unwrap());
        let budget = Budget::new(Some(8 << 20));
        let terms = Terms::new_in(store.snapshot(), &budget).unwrap();
        let (rules, _held) = read_rules(&base, &terms, &budget, &|| Ok(())).unwrap();
        let compiled = engine::compile(&rules, &terms, &mut WorkingWarnings::new(&budget)).unwrap();
        let r = &compiled[0];
        let g = Graph::with_base(base);
        let plan = engine::plan(r, &[(0, g.len())], Some(&g)).unwrap();
        let abort = AtomicBool::new(false);
        let evaluate = || {
            let mut ev = Eval::new(
                &g,
                &terms,
                r,
                &plan,
                g.len(),
                &abort,
                None,
                usize::MAX,
                Mode::New,
                &budget,
            );
            ev.run(0, &mut vec![0; r.nvars], None);
            (ev.err.take(), ev.out.len())
        };
        assert!(matches!(evaluate(), (None, 1)));
        let _pressure = Held::try_new_exact(&budget, budget.available() - 64 * 1024).unwrap();
        let before = budget.used();
        let (err, count) = evaluate();
        assert!(
            err.as_ref().and_then(BudgetFailure::from_anyhow).is_some(),
            "{err:?}, emitted {count}"
        );
        assert_eq!(count, 0);
        assert_eq!(budget.used(), before);
    }
}

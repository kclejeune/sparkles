//! The rule program frontend (item 839's plan, §22.3): a rule text with relation atoms or
//! `not` (spec C24 §6.2) compiles to an [`ir::Program`](crate::ir::Program), with its
//! Jena rules compiled exactly as [`compile`](super::compile) compiles them.

use super::Slot;
use super::{
    BuiltinOut, CompileFailure, ConstantMode, Control, FlatRule, compile_builtin, compile_credit,
    compile_one, compiler_label, flatten, rule_slot, unsupported,
};
use crate::budget::{Budget, BudgetFailure, Held, WorkingWarnings};
use crate::builtins::HeadAction;
use crate::ir::{self, Head, IAtom, IBuiltin, Literal, Relations};
use crate::parser::{Clause, Direction, Node, Rule};
use crate::terms::Terms;
use rustc_hash::FxHashMap;
use smallvec::SmallVec;
use std::collections::HashSet;
use std::sync::Arc;

/// A compiled rule program, with what an explanation names of each of its rules: the
/// line of the rule text and the index of the parsed rule it came from.
pub(crate) struct ProgramInfo {
    pub program: ir::Program,
    /// `(line, parsed)` of each rule of `program`, or empty when no rule text made it
    pub lines: Vec<(usize, usize)>,
    _held: Held,
}

impl ProgramInfo {
    /// A program that no rule text made, whose rules have no lines.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn bare(program: ir::Program, budget: &Arc<Budget>) -> ProgramInfo {
        ProgramInfo {
            program,
            lines: Vec::new(),
            _held: Held::new(budget),
        }
    }
}

/// Compile `rules`, a rule text that [`uses_program`](crate::parser::uses_program), over
/// `terms`, and check and stratify it as one program (Q7). Backward rules are compiled
/// only when `backward` is set, as for query-time reasoning, and are otherwise skipped
/// with the warning [`compile`](super::compile) gives. A rule without a relation atom or
/// `not` compiles as [`compile`](super::compile) compiles it, with the same warnings and
/// skips, and enters the program through [`ir::Rule::from_crule`]. A head variable that
/// the body of a rule with relations does not bind is an existential, which lowering
/// refuses until the restricted chase exists (Phase 6).
pub(crate) fn compile(
    rules: &[Rule],
    terms: &Terms,
    warnings: &mut WorkingWarnings,
    backward: bool,
) -> anyhow::Result<ProgramInfo> {
    compile_with(
        rules,
        terms,
        warnings,
        backward,
        None,
        true,
        ConstantMode::new(Control::Uncontrolled),
    )
}

/// [`compile`], with configurable static weak-acyclicity enforcement for existential
/// rules.
pub(crate) fn compile_with_acyclicity(
    rules: &[Rule],
    terms: &Terms,
    warnings: &mut WorkingWarnings,
    backward: bool,
    check_acyclicity: bool,
) -> anyhow::Result<ProgramInfo> {
    compile_with(
        rules,
        terms,
        warnings,
        backward,
        None,
        check_acyclicity,
        ConstantMode::new(Control::Uncontrolled),
    )
}

/// [`compile`], admitting vocabulary reconstruction scratch on constant lookups
/// against the term table's budget and polling live controls.
pub(crate) fn compile_controlled(
    rules: &[Rule],
    terms: &Terms,
    warnings: &mut WorkingWarnings,
    backward: bool,
    check: &mut dyn FnMut() -> anyhow::Result<()>,
) -> anyhow::Result<ProgramInfo> {
    compile_with(
        rules,
        terms,
        warnings,
        backward,
        None,
        true,
        ConstantMode::controlled(check),
    )
}

/// What a caller that compiles one rule text many times, such as a session per query,
/// knows of the text already: it passed [`check_program_includes`] and whether it is an
/// [`owl_program`]. Both depend only on the text.
///
/// [`check_program_includes`]: crate::parser::check_program_includes
/// [`owl_program`]: crate::parser::owl_program
#[derive(Clone, Copy, Debug)]
pub(crate) struct Checked {
    pub owl: bool,
}

impl Checked {
    /// Check `rules` once, as each compile would.
    pub(crate) fn of(rules: &[Rule]) -> anyhow::Result<Checked> {
        crate::parser::check_program_includes(rules)?;
        Ok(Checked {
            owl: crate::parser::owl_program(rules),
        })
    }
}

/// [`compile_controlled`] for a rule text that `checked` describes.
pub(crate) fn compile_checked(
    rules: &[Rule],
    checked: Checked,
    terms: &Terms,
    warnings: &mut WorkingWarnings,
    backward: bool,
    check: &mut dyn FnMut() -> anyhow::Result<()>,
) -> anyhow::Result<ProgramInfo> {
    compile_with(
        rules,
        terms,
        warnings,
        backward,
        Some(checked),
        true,
        ConstantMode::controlled(check),
    )
}

fn compile_with(
    rules: &[Rule],
    terms: &Terms,
    warnings: &mut WorkingWarnings,
    backward: bool,
    checked: Option<Checked>,
    check_acyclicity: bool,
    mut mode: ConstantMode<'_>,
) -> anyhow::Result<ProgramInfo> {
    mode.poll_anyhow()?;
    let checked = match checked {
        Some(c) => c,
        None => Checked::of(rules)?,
    };
    let budget = terms.budget();
    let (bytes, emitted) =
        compile_credit::prewalk(rules, backward).map_err(|e| mode.fail_memory_anyhow(e))?;
    let mut working =
        Held::try_new_exact(&budget, bytes).map_err(|e| mode.fail_memory_anyhow(e))?;
    let mut flat = Vec::with_capacity(emitted);
    for (parsed, r) in rules.iter().enumerate() {
        mode.poll_anyhow()?;
        if r.direction == Direction::Backward && !backward {
            let label = compiler_label(r).map_err(|e| mode.fail_memory_anyhow(e))?;
            warnings
                .push_fmt(format_args!(
                    "rule '{label}' (line {}): backward rules ('<-') are not supported by forward materialization; skipped",
                    r.line
                ))
                .map_err(|e| mode.fail_memory_anyhow(e))?;
            continue;
        }
        if r.body.iter().any(|c| matches!(c, Clause::Rule(_))) {
            let label = compiler_label(r).map_err(|e| mode.fail_memory_anyhow(e))?;
            warnings
                .push_fmt(format_args!(
                    "rule '{label}': nested rule in a body; skipped"
                ))
                .map_err(|e| mode.fail_memory_anyhow(e))?;
            continue;
        }
        let label = compiler_label(r).map_err(|e| mode.fail_memory_anyhow(e))?;
        flatten(r, &[], label, (r.line, parsed), &mut flat);
    }
    // the IR rules are larger than the compiled rules the prewalk counts: each literal or
    // head holds an atom with its arguments, each rule its names, and the catalog the
    // relations' names, all charged before any of them is made
    let mut ir_bytes = 0usize;
    for f in &flat {
        let body = compile_credit::Shape::clauses(f.body.iter().copied())
            .map_err(|e| mode.fail_memory_anyhow(e))?;
        let head = compile_credit::Shape::clauses(f.head.iter().copied())
            .map_err(|e| mode.fail_memory_anyhow(e))?;
        let clauses = body.clauses.saturating_add(head.clauses);
        ir_bytes =
            ir_bytes
                .saturating_add(size_of::<ir::Rule>() + f.name.len())
                .saturating_add(clauses.saturating_mul(
                    size_of::<Literal>() + size_of::<Head>() + 3 * size_of::<Slot>(),
                ))
                .saturating_add(
                    body.args
                        .saturating_add(head.args)
                        .saturating_mul(size_of::<Slot>() + 2 * size_of::<usize>()),
                )
                .saturating_add(
                    body.vars
                        .saturating_add(head.vars)
                        .saturating_mul(size_of::<String>())
                        .saturating_add(body.var_bytes + head.var_bytes),
                )
                .saturating_add(2 * size_of::<(usize, usize)>() + size_of::<Option<Box<str>>>());
        for c in f.body.iter().chain(&f.head) {
            let a = match c {
                Clause::Relation(a) => a,
                Clause::Not(inner) => match &**inner {
                    Clause::Relation(a) => a,
                    _ => continue,
                },
                _ => continue,
            };
            ir_bytes = ir_bytes.saturating_add(2 * a.name.len() + 64);
        }
    }
    working
        .try_grow(ir_bytes)
        .map_err(|e| mode.fail_memory_anyhow(e))?;
    // the relations, in the order the rules first name them, with the parser's arities
    let mut relations = Relations::default();
    let mut ids: FxHashMap<&str, ir::RelId> = FxHashMap::default();
    for f in &flat {
        for c in f.body.iter().chain(&f.head) {
            let atom = match c {
                Clause::Relation(a) => a,
                Clause::Not(inner) => match &**inner {
                    Clause::Relation(a) => a,
                    _ => continue,
                },
                _ => continue,
            };
            if !ids.contains_key(atom.name.as_str()) {
                let id = relations
                    .declare(&atom.name, atom.args.len() as u16, false)
                    .map_err(|e| anyhow::anyhow!("relation '{}': {e:?}", atom.name))?;
                ids.insert(atom.name.as_str(), id);
            }
        }
    }
    let mut out = Vec::with_capacity(flat.len());
    let mut lines = Vec::with_capacity(flat.len());
    let mut includes: Vec<Option<Box<str>>> = Vec::with_capacity(flat.len());
    let mut occurrence = 0usize;
    for f in &flat {
        mode.poll_anyhow()?;
        let ir_rule = f.datalog
            || !f.existentials.is_empty()
            || f.body
                .iter()
                .chain(&f.head)
                .any(|c| matches!(c, Clause::Relation(_) | Clause::Not(_)));
        let compiled = if ir_rule {
            compile_ir_one(f, terms, warnings, &budget, &ids, &mut mode)
        } else {
            compile_one(f, terms, warnings, &budget, &mut mode).map(|r| {
                r.map(|(c, info)| {
                    let mut rule = ir::Rule::from_crule(&c);
                    rule.vars = info.vars;
                    rule
                })
            })
        };
        match compiled {
            Ok(Some(mut rule)) => {
                for l in &mut rule.body {
                    if let Literal::Builtin(b) = l {
                        b.origin = Some(occurrence);
                        occurrence = occurrence.checked_add(1).ok_or_else(|| {
                            mode.fail_memory_anyhow(BudgetFailure::parent(
                                sparkles_budget::ParentRefused::Overflow,
                            ))
                        })?;
                    }
                }
                out.push(rule);
                lines.push((f.line, f.parsed));
                includes.push(rules[f.parsed].include.as_deref().map(Box::from));
            }
            Ok(None) => {}
            Err(CompileFailure::Unsupported(msg, held)) => {
                let pushed = warnings.push_fmt(format_args!("rule '{}': {msg}; skipped", f.name));
                drop(msg);
                drop(held);
                pushed.map_err(|e| mode.fail_memory_anyhow(e))?
            }
            Err(CompileFailure::Memory(error)) => return Err(mode.fail_memory_anyhow(error)),
            Err(CompileFailure::Control(error)) => return Err(error),
        }
    }
    drop(flat);
    drop(working);
    let mut held = Held::new(&budget);
    held.try_grow(lines.capacity() * size_of::<(usize, usize)>())
        .map_err(|e| mode.fail_memory_anyhow(e))?;
    working = held;
    let vocab = match mode.check() {
        None => ir::Vocab::of(terms),
        Some(check) => ir::Vocab::try_of_controlled(terms, check)?,
    };
    let mut program =
        ir::Program::new_with_acyclicity(relations, out, &vocab, &budget, check_acyclicity)
            .map_err(|e| match e {
                ir::ProgramError::Memory(m) => mode.fail_memory_anyhow(m),
                e => anyhow::anyhow!("{e}"),
            })?;
    program.ordered = !program.strata.has_negation && checked.owl;
    if includes.iter().any(Option::is_some) {
        program
            .set_includes(includes)
            .map_err(|e| mode.fail_memory_anyhow(e))?;
    }
    Ok(ProgramInfo {
        program,
        lines,
        _held: working,
    })
}

/// [`compile_one`] for a rule with relation atoms or `not`: its body literals in text
/// order, with `noValue`'s positional wildcards, and its heads, where a head variable the
/// body does not bind is an existential.
fn compile_ir_one<'a>(
    f: &FlatRule<'a>,
    terms: &Terms,
    warnings: &mut WorkingWarnings,
    budget: &Arc<Budget>,
    ids: &FxHashMap<&str, ir::RelId>,
    mode: &mut ConstantMode<'_>,
) -> Result<Option<ir::Rule>, CompileFailure> {
    let body_shape = compile_credit::Shape::clauses(f.body.iter().copied())?;
    let head_shape = compile_credit::Shape::clauses(f.head.iter().copied())?;
    let mut vars: FxHashMap<&'a str, usize> =
        FxHashMap::with_capacity_and_hasher(body_shape.vars + head_shape.vars, Default::default());
    let mut var = |v: &'a str| -> usize {
        let n = vars.len();
        *vars.entry(v).or_insert(n)
    };
    // the atom of a triple or relation clause
    let atom = |c: &'a Clause,
                var: &mut dyn FnMut(&'a str) -> usize,
                mode: &mut ConstantMode<'_>|
     -> Result<Option<IAtom>, CompileFailure> {
        Ok(Some(match c {
            Clause::Triple(t) => IAtom::triple(
                rule_slot(&t.subject, var, terms, budget, mode)?,
                rule_slot(&t.predicate, var, terms, budget, mode)?,
                rule_slot(&t.object, var, terms, budget, mode)?,
            ),
            Clause::Relation(a) => {
                let mut args: SmallVec<[Slot; 4]> = SmallVec::with_capacity(a.args.len());
                for n in &a.args {
                    args.push(rule_slot(n, var, terms, budget, mode)?);
                }
                IAtom {
                    pred: ir::Pred::Rel(ids[a.name.as_str()]),
                    args,
                }
            }
            _ => return Ok(None),
        }))
    };
    let names_of = |c: &'a Clause| -> Vec<&'a str> {
        let nodes: Vec<&'a Node> = match c {
            Clause::Triple(t) => vec![&t.subject, &t.predicate, &t.object],
            Clause::Relation(a) => a.args.iter().collect(),
            _ => Vec::new(),
        };
        nodes
            .into_iter()
            .filter_map(|n| match n {
                Node::Var(v) => Some(v.as_str()),
                _ => None,
            })
            .collect()
    };
    let mut body = Vec::with_capacity(body_shape.clauses);
    // variables bound at the current textual position, for `noValue`'s wildcards
    let mut bound: HashSet<&str> = HashSet::with_capacity(body_shape.vars);
    for &c in &f.body {
        match c {
            Clause::Triple(_) | Clause::Relation(_) => {
                let a = atom(c, &mut var, mode)?.expect("an atom");
                bound.extend(names_of(c));
                body.push(Literal::Pos(a));
            }
            Clause::Not(inner) => {
                let Some(a) = atom(inner, &mut var, mode)? else {
                    return Err(unsupported(
                        budget,
                        format_args!("'not' applies to a triple pattern or a relation atom"),
                    ));
                };
                body.push(Literal::Neg(a));
            }
            Clause::Builtin(b) => {
                let mut slot_of = |n: &'a Node| rule_slot(n, &mut var, terms, budget, mode);
                match compile_builtin(b, &mut bound, &mut slot_of, budget)? {
                    BuiltinOut::Call(call) => body.push(Literal::Builtin(IBuiltin::of(&call))),
                    BuiltinOut::Holds => {}
                    BuiltinOut::Never => return Ok(None),
                }
            }
            Clause::Rule(_) => unreachable!("flattened"),
        }
    }
    let mut head = Vec::with_capacity(head_shape.clauses);
    for &c in &f.head {
        match c {
            Clause::Triple(_) | Clause::Relation(_) => {
                let a = atom(c, &mut var, mode)?.expect("an atom");
                if a.args.contains(&Slot::Any) {
                    return Err(unsupported(budget, format_args!("wildcard in a head atom")));
                }
                head.push(Head::Atom(a));
            }
            Clause::Builtin(b) => match HeadAction::from_name(&b.name) {
                Some(Ok(action)) => {
                    let mut args = SmallVec::with_capacity(b.args.len());
                    for argument in &b.args {
                        args.push(rule_slot(argument, &mut var, terms, budget, mode)?);
                    }
                    if args.len() != 3 {
                        return Err(unsupported(
                            budget,
                            format_args!("{} expects 3 arguments", b.name),
                        ));
                    }
                    head.push(Head::Action(action, args));
                }
                Some(Err(())) if matches!(b.name.as_str(), "table" | "tableAll") => {}
                Some(Err(())) => {
                    warnings.push_fmt(format_args!(
                        "rule '{}': head builtin '{}' ignored",
                        f.name, b.name
                    ))?;
                }
                None => {
                    warnings.push_fmt(format_args!(
                        "rule '{}': unsupported head builtin '{}' ignored",
                        f.name, b.name
                    ))?;
                }
            },
            Clause::Not(_) => {
                return Err(unsupported(budget, format_args!("'not' in a head")));
            }
            Clause::Rule(_) => unreachable!("flattened"),
        }
    }
    if head.is_empty() {
        return Ok(None);
    }
    let nvars = vars.len();
    // the head variables that no positive atom or builtin output binds
    let mut binds = vec![false; nvars];
    for l in &body {
        match l {
            Literal::Pos(a) => {
                for s in &a.args {
                    if let Slot::Var(v) = s {
                        binds[*v] = true;
                    }
                }
            }
            Literal::Builtin(b) => b.outputs.iter().for_each(|&v| binds[v] = true),
            Literal::Neg(_) => {}
        }
    }
    let has_rel_or_not = f
        .body
        .iter()
        .chain(&f.head)
        .any(|c| matches!(c, Clause::Relation(_) | Clause::Not(_)));
    let implicit_existentials = f.datalog || has_rel_or_not;
    let mut exists = Vec::new();
    for h in &head {
        let args = match h {
            Head::Atom(a) => &a.args[..],
            Head::Action(_, args) => &args[..],
        };
        for s in args {
            if let Slot::Var(v) = s {
                let explicit = f
                    .existentials
                    .iter()
                    .any(|name| vars.get(name.as_str()) == Some(v));
                if (explicit || (implicit_existentials && !binds[*v])) && !exists.contains(v) {
                    exists.push(*v);
                }
            }
        }
    }
    for name in f.existentials {
        if let Some(&v) = vars.get(name.as_str())
            && !exists.contains(&v)
        {
            exists.push(v);
        }
    }
    let mut names = vec![String::new(); nvars];
    for (n, &i) in &vars {
        names[i] = (*n).to_owned();
    }
    Ok(Some(ir::Rule {
        name: f.name.clone(),
        nvars,
        body,
        head,
        exists,
        vars: names,
    }))
}

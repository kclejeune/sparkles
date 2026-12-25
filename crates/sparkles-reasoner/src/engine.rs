//! Rule compilation and semi-naive forward chaining over id-level triples.

use crate::budget::{Budget, BudgetFailure, Held, WorkingWarnings, table_bytes, table_grown};
mod compile_credit;
use crate::builtins::{BuiltinKind, HeadAction};
use crate::facts::{BaseRange, Memo};
use crate::graph::{Cands, Graph, Triple};
use crate::parser::{BuiltinCall, Clause, Direction, Node, Rule};
use crate::terms::{BudgetRegex, Terms};
use oxrdf::Term;
use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};
use std::collections::HashSet;
use std::mem::size_of;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

pub(crate) mod agenda;
mod chase;
mod equality_merge;
pub(crate) mod frontend;
#[cfg(feature = "plan-probe")]
pub(crate) mod planprobe;
#[cfg(test)]
mod round_tests;
pub(crate) mod sampled;
pub(crate) mod stratified;

// ================================================================== compile ====

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum Slot {
    Var(usize),
    Const(u64),
    Any,
}

#[derive(Clone, Debug)]
pub(crate) struct Atom {
    pub s: Slot,
    pub p: Slot,
    pub o: Slot,
}

#[derive(Debug)]
pub(crate) struct CBuiltin {
    /// Stable textual occurrence across copies of the same compiled program.
    pub origin: usize,
    pub kind: BuiltinKind,
    pub args: Vec<Slot>,
    /// variables that must be bound before the call
    pub inputs: Vec<usize>,
    /// variables the call binds
    pub outputs: Vec<usize>,
    /// pre-compiled pattern for `regex` with a constant pattern
    pub regex: Option<Arc<BudgetRegex>>,
}

#[derive(Debug)]
pub(crate) enum CHead {
    Triple(Slot, Slot, Slot),
    Action(HeadAction, Vec<Slot>),
}

#[derive(Debug)]
pub(crate) struct CRule {
    pub name: String,
    pub nvars: usize,
    pub atoms: Vec<Atom>,
    pub builtins: Vec<CBuiltin>,
    pub head: Vec<CHead>,
}

struct FlatRule<'a> {
    name: String,
    line: usize,
    /// the index of the parsed rule it came from
    parsed: usize,
    datalog: bool,
    existentials: &'a [String],
    body: Vec<&'a Clause>,
    head: Vec<&'a Clause>,
}

/// What an explanation names of a compiled rule: its variables by number, the names of
/// its builtins in body order, and the line of the rule text it came from.
#[derive(Clone, Debug, Default)]
pub(crate) struct RuleInfo {
    pub vars: Vec<String>,
    pub builtins: Vec<String>,
    pub line: usize,
    /// the index, among the rules compiled, of the parsed rule this one came from
    pub parsed: usize,
}

#[cfg(test)]
thread_local! { static COMPILE_FLATTENS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }

/// Flatten nested rules in heads: `B1 -> [H <- B2]` materializes exactly like
/// `B1, B2 -> H` (and the same for nested forward rules).
fn flatten<'a>(
    r: &'a Rule,
    prefix: &[&'a Clause],
    name: String,
    (line, parsed): (usize, usize),
    out: &mut Vec<FlatRule<'a>>,
) {
    #[cfg(test)]
    COMPILE_FLATTENS.with(|n| n.set(n.get() + 1));
    let own_body = r
        .body
        .iter()
        .filter(|c| !matches!(c, Clause::Rule(_)))
        .count();
    let mut body = Vec::with_capacity(prefix.len() + own_body);
    body.extend_from_slice(prefix);
    body.extend(r.body.iter().filter(|c| !matches!(c, Clause::Rule(_))));
    let mut head = Vec::with_capacity(
        r.head
            .iter()
            .filter(|c| !matches!(c, Clause::Rule(_)))
            .count(),
    );
    let mut nested = 0;
    for c in &r.head {
        match c {
            Clause::Rule(inner) => {
                nested += 1;
                let n = inner.name.clone().unwrap_or_else(|| {
                    use std::fmt::Write;
                    let mut n =
                        String::with_capacity(name.len() + 1 + compile_credit::digits(nested));
                    write!(&mut n, "{name}/{nested}").expect("String formatting");
                    n
                });
                flatten(inner, &body, n, (inner.line, parsed), out);
            }
            c => head.push(c),
        }
    }
    if !head.is_empty() || nested == 0 {
        out.push(FlatRule {
            name,
            line,
            parsed,
            datalog: r.datalog,
            existentials: &r.existentials,
            body,
            head,
        });
    }
}

/// Private compiled payloads lend immutable syntax to the whole evaluation.
pub(crate) struct CompiledRules {
    rules: Vec<CRule>,
    _held: Held,
}
impl CompiledRules {
    pub fn as_slice(&self) -> &[CRule] {
        &self.rules
    }
    pub fn into_parts(self) -> (Vec<CRule>, Held) {
        (self.rules, self._held)
    }
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn iter(&self) -> std::slice::Iter<'_, CRule> {
        self.rules.iter()
    }
}
impl std::ops::Deref for CompiledRules {
    type Target = [CRule];
    fn deref(&self) -> &Self::Target {
        self.as_slice()
    }
}
pub(crate) struct CompiledInfo {
    rules: CompiledRules,
    infos: Vec<RuleInfo>,
    _infos_held: Held,
}
impl CompiledInfo {
    pub fn rules(&self) -> &[CRule] {
        self.rules.as_slice()
    }
    pub fn infos(&self) -> &[RuleInfo] {
        &self.infos
    }
    /// The rules, their infos and the charges of both, for a caller that merges them
    /// with the lowered rules of a program.
    pub fn into_parts(self) -> (Vec<CRule>, Vec<RuleInfo>, (Held, Held)) {
        let Self {
            rules: CompiledRules { rules, _held },
            infos,
            _infos_held,
        } = self;
        (rules, infos, (_held, _infos_held))
    }
    pub fn into_rules(self) -> CompiledRules {
        let Self {
            rules,
            infos,
            _infos_held,
        } = self;
        drop(infos);
        drop(_infos_held);
        rules
    }
}

/// Compile parsed rules for materialization. Unsupported rules are skipped with a
/// warning, backward rules among them.
pub(crate) fn compile(
    rules: &[Rule],
    terms: &Terms,
    warnings: &mut WorkingWarnings,
) -> Result<CompiledRules, BudgetFailure> {
    compile_info(rules, terms, warnings, false).map(CompiledInfo::into_rules)
}

/// [`compile`], with backward rules too when `backward` is set (for query-time
/// reasoning, spec F17 §5.1), and with what an explanation names of
/// each rule, in the same order.
pub(crate) fn compile_info(
    rules: &[Rule],
    terms: &Terms,
    warnings: &mut WorkingWarnings,
    backward: bool,
) -> Result<CompiledInfo, BudgetFailure> {
    match compile_with(
        rules,
        terms,
        warnings,
        backward,
        ConstantMode::new(Control::Uncontrolled),
    ) {
        Ok(compiled) => Ok(compiled),
        Err(CompileError::Memory(error)) => Err(error),
        Err(CompileError::Control(_)) => {
            unreachable!("uncontrolled compilation has no control callback")
        }
    }
}

/// [`compile_info`], admitting vocabulary reconstruction scratch on constant lookups
/// against the term table's budget and polling live controls.
pub(crate) fn compile_info_controlled(
    rules: &[Rule],
    terms: &Terms,
    warnings: &mut WorkingWarnings,
    backward: bool,
    check: &mut dyn FnMut() -> anyhow::Result<()>,
) -> anyhow::Result<CompiledInfo> {
    match compile_with(
        rules,
        terms,
        warnings,
        backward,
        ConstantMode::controlled(check),
    ) {
        Ok(compiled) => Ok(compiled),
        Err(CompileError::Memory(error)) => Err(error.into()),
        Err(CompileError::Control(error)) => Err(error),
    }
}

fn compiler_message(args: std::fmt::Arguments<'_>) -> Result<String, BudgetFailure> {
    use std::fmt::Write;
    let len = crate::budget::format_len(args)?;
    let mut message = String::with_capacity(len);
    message.write_fmt(args).expect("private String formatting");
    Ok(message)
}
fn compiler_label(rule: &Rule) -> Result<String, BudgetFailure> {
    match &rule.name {
        Some(name) => Ok(name.clone()),
        None => compiler_message(format_args!("rule@line {}", rule.line)),
    }
}

enum CompileError {
    Memory(BudgetFailure),
    Control(anyhow::Error),
}

/// How one compile resolves the constants of its rules: with or without live controls,
/// and with the ids of the IRIs it has resolved already, so that an IRI that many rules
/// name, such as `rdf:type`, is looked up in the vocabulary once per compile.
pub(super) struct ConstantMode<'a> {
    control: Control<'a>,
    /// the ids of the IRIs resolved so far, charged to the term table's budget; an IRI
    /// that does not fit is looked up again the next time instead
    memo: FxHashMap<oxrdf::NamedNode, u64>,
    memo_held: Option<Held>,
}

pub(super) enum Control<'a> {
    Uncontrolled,
    Controlled(&'a mut dyn FnMut() -> anyhow::Result<()>),
}

impl<'a> ConstantMode<'a> {
    pub(super) fn new(control: Control<'a>) -> ConstantMode<'a> {
        ConstantMode {
            control,
            memo: FxHashMap::default(),
            memo_held: None,
        }
    }

    pub(super) fn controlled(check: &'a mut dyn FnMut() -> anyhow::Result<()>) -> ConstantMode<'a> {
        ConstantMode::new(Control::Controlled(check))
    }

    /// The live controls, when the compile has them.
    pub(super) fn check(&mut self) -> Option<&mut (dyn FnMut() -> anyhow::Result<()> + 'a)> {
        match &mut self.control {
            Control::Uncontrolled => None,
            Control::Controlled(check) => Some(&mut **check),
        }
    }
}

impl ConstantMode<'_> {
    fn poll(&mut self) -> Result<(), CompileError> {
        if let Control::Controlled(check) = &mut self.control {
            check().map_err(CompileError::Control)?;
        }
        Ok(())
    }

    fn fail_memory(&mut self, error: BudgetFailure) -> CompileError {
        if let Err(control) = self.poll() {
            return control;
        }
        CompileError::Memory(error)
    }

    fn poll_anyhow(&mut self) -> anyhow::Result<()> {
        if let Control::Controlled(check) = &mut self.control {
            check()?;
        }
        Ok(())
    }

    fn fail_memory_anyhow(&mut self, error: BudgetFailure) -> anyhow::Error {
        if let Err(control) = self.poll_anyhow() {
            return control;
        }
        error.into()
    }

    fn lookup_rule(&mut self, terms: &Terms, term: &Term) -> Result<u64, CompileFailure> {
        if let Term::NamedNode(iri) = term
            && let Some(&id) = self.memo.get(iri)
        {
            if let Control::Controlled(check) = &mut self.control {
                check().map_err(CompileFailure::Control)?;
            }
            return Ok(id);
        }
        let id =
            match &mut self.control {
                Control::Uncontrolled => terms.id_for_rule(term).map_err(CompileFailure::Memory)?,
                Control::Controlled(check) => terms
                    .try_id_for_rule_controlled(term, check)
                    .map_err(|error| match BudgetFailure::from_anyhow(&error) {
                        Some(memory) => CompileFailure::Memory(memory),
                        None => CompileFailure::Control(error),
                    })?,
            };
        if let Term::NamedNode(iri) = term {
            // an entry holds the IRI's bytes, its id and the map's slot
            let bytes = iri
                .as_str()
                .len()
                .saturating_add(size_of::<(oxrdf::NamedNode, u64)>() + 8);
            let held = self
                .memo_held
                .get_or_insert_with(|| Held::new(&terms.budget()));
            if held.try_grow(bytes).is_ok() {
                self.memo.insert(iri.clone(), id);
            }
        }
        Ok(id)
    }
}

fn rule_slot<'a>(
    n: &'a Node,
    var: &mut dyn FnMut(&'a str) -> usize,
    terms: &Terms,
    budget: &Arc<Budget>,
    mode: &mut ConstantMode<'_>,
) -> Result<Slot, CompileFailure> {
    Ok(match n {
        Node::Var(v) => Slot::Var(var(v)),
        Node::Const(t) => Slot::Const(mode.lookup_rule(terms, t)?),
        Node::Any => Slot::Any,
        Node::Functor(name, _) => {
            return Err(unsupported(
                budget,
                format_args!(
                    "functor term '{name}(…)' is not supported by forward materialization"
                ),
            ));
        }
    })
}

fn compile_with(
    rules: &[Rule],
    terms: &Terms,
    warnings: &mut WorkingWarnings,
    backward: bool,
    mut mode: ConstantMode<'_>,
) -> Result<CompiledInfo, CompileError> {
    // a rule text with relations or `not` is a rule program, which every path compiles
    // through `frontend::compile`; here its rules would be skipped
    debug_assert!(
        !crate::parser::uses_program(rules),
        "a rule program compiled as Jena rules"
    );
    mode.poll()?;
    let budget = terms.budget();
    let (bytes, emitted) =
        compile_credit::prewalk(rules, backward).map_err(|e| mode.fail_memory(e))?;
    let mut working = Held::try_new_exact(&budget, bytes).map_err(|e| mode.fail_memory(e))?;
    let mut flat = Vec::with_capacity(emitted);
    for (parsed, r) in rules.iter().enumerate() {
        mode.poll()?;
        if r.direction == Direction::Backward && !backward {
            let label = compiler_label(r).map_err(|e| mode.fail_memory(e))?;
            warnings
                .push_fmt(format_args!(
                    "rule '{label}' (line {}): backward rules ('<-') are not supported by forward materialization; skipped",
                    r.line
                ))
                .map_err(|e| mode.fail_memory(e))?;
            continue;
        }
        if r.body.iter().any(|c| matches!(c, Clause::Rule(_))) {
            let label = compiler_label(r).map_err(|e| mode.fail_memory(e))?;
            warnings
                .push_fmt(format_args!(
                    "rule '{label}': nested rule in a body; skipped"
                ))
                .map_err(|e| mode.fail_memory(e))?;
            continue;
        }
        let label = compiler_label(r).map_err(|e| mode.fail_memory(e))?;
        flatten(r, &[], label, (r.line, parsed), &mut flat);
    }
    let mut out = Vec::with_capacity(emitted);
    let mut infos = Vec::with_capacity(emitted);
    let mut occurrence = 0usize;
    for f in &flat {
        mode.poll()?;
        match compile_one(f, terms, warnings, &budget, &mut mode) {
            Ok(Some((mut c, info))) => {
                for call in &mut c.builtins {
                    call.origin = occurrence;
                    occurrence = occurrence.checked_add(1).ok_or_else(|| {
                        mode.fail_memory(BudgetFailure::parent(
                            sparkles_budget::ParentRefused::Overflow,
                        ))
                    })?;
                }
                out.push(c);
                infos.push(info);
            }
            Ok(None) => {}
            Err(CompileFailure::Unsupported(msg, held)) => {
                let pushed = warnings.push_fmt(format_args!("rule '{}': {msg}; skipped", f.name));
                drop(msg);
                drop(held);
                pushed.map_err(|e| mode.fail_memory(e))?
            }
            Err(CompileFailure::Memory(error)) => return Err(mode.fail_memory(error)),
            Err(CompileFailure::Control(error)) => return Err(CompileError::Control(error)),
        }
    }
    let mut rule_bytes = out
        .capacity()
        .checked_mul(size_of::<CRule>())
        .ok_or_else(|| {
            mode.fail_memory(BudgetFailure::parent(
                sparkles_budget::ParentRefused::Overflow,
            ))
        })?;
    let mut info_bytes = infos
        .capacity()
        .checked_mul(size_of::<RuleInfo>())
        .ok_or_else(|| {
            mode.fail_memory(BudgetFailure::parent(
                sparkles_budget::ParentRefused::Overflow,
            ))
        })?;
    for rule in &out {
        rule_bytes = rule_bytes
            .checked_add(compile_credit::rule_bytes(rule).map_err(|e| mode.fail_memory(e))?)
            .ok_or_else(|| {
                mode.fail_memory(BudgetFailure::parent(
                    sparkles_budget::ParentRefused::Overflow,
                ))
            })?;
    }
    for info in &infos {
        info_bytes = info_bytes
            .checked_add(compile_credit::info_bytes(info).map_err(|e| mode.fail_memory(e))?)
            .ok_or_else(|| {
                mode.fail_memory(BudgetFailure::parent(
                    sparkles_budget::ParentRefused::Overflow,
                ))
            })?;
    }
    let retained = rule_bytes.checked_add(info_bytes).ok_or_else(|| {
        mode.fail_memory(BudgetFailure::parent(
            sparkles_budget::ParentRefused::Overflow,
        ))
    })?;
    if retained > working.bytes() {
        working
            .try_grow(retained - working.bytes())
            .map_err(|e| mode.fail_memory(e))?;
    }
    let rules = CompiledRules {
        rules: out,
        _held: working.split(rule_bytes),
    };
    let compiled = CompiledInfo {
        rules,
        infos,
        _infos_held: working.split(info_bytes),
    };
    drop(flat);
    drop(working);
    Ok(compiled)
}

enum CompileFailure {
    /// A rule the compiler skips, with the credit for its message. A rule fails on
    /// its first error, so its message is charged only on that path.
    Unsupported(String, Held),
    Memory(BudgetFailure),
    Control(anyhow::Error),
}
/// The skip message for a rule, charged to `budget` before it is formatted.
fn unsupported(budget: &Arc<Budget>, args: std::fmt::Arguments<'_>) -> CompileFailure {
    use std::fmt::Write;
    let len = match crate::budget::format_len(args) {
        Ok(len) => len,
        Err(error) => return CompileFailure::Memory(error),
    };
    let held = match Held::try_new_exact(budget, len) {
        Ok(held) => held,
        Err(error) => return CompileFailure::Memory(error),
    };
    let mut message = String::with_capacity(len);
    message.write_fmt(args).expect("private String formatting");
    CompileFailure::Unsupported(message, held)
}
impl From<BudgetFailure> for CompileFailure {
    fn from(value: BudgetFailure) -> Self {
        Self::Memory(value)
    }
}

fn compile_one<'a>(
    f: &FlatRule<'a>,
    terms: &Terms,
    warnings: &mut WorkingWarnings,
    budget: &Arc<Budget>,
    mode: &mut ConstantMode<'_>,
) -> Result<Option<(CRule, RuleInfo)>, CompileFailure> {
    let body_shape = compile_credit::Shape::clauses(f.body.iter().copied())?;
    let head_shape = compile_credit::Shape::clauses(f.head.iter().copied())?;
    let mut vars: FxHashMap<&'a str, usize> =
        FxHashMap::with_capacity_and_hasher(body_shape.vars + head_shape.vars, Default::default());
    let mut builtin_names: Vec<String> = Vec::with_capacity(body_shape.builtins);
    let mut var = |v: &'a str| -> usize {
        let n = vars.len();
        *vars.entry(v).or_insert(n)
    };
    let mut atoms = Vec::with_capacity(body_shape.atoms);
    let mut builtins = Vec::with_capacity(body_shape.builtins);
    // variables bound at the current textual position (Jena evaluates bodies left to right)
    let mut bound: HashSet<&str> = HashSet::with_capacity(body_shape.vars);
    for &c in &f.body {
        match c {
            Clause::Triple(t) => {
                let a = Atom {
                    s: rule_slot(&t.subject, &mut var, terms, budget, mode)?,
                    p: rule_slot(&t.predicate, &mut var, terms, budget, mode)?,
                    o: rule_slot(&t.object, &mut var, terms, budget, mode)?,
                };
                for n in [&t.subject, &t.predicate, &t.object] {
                    if let Node::Var(v) = n {
                        bound.insert(v.as_str());
                    }
                }
                atoms.push(a);
            }
            Clause::Builtin(b) => {
                let mut slot_of = |n: &'a Node| rule_slot(n, &mut var, terms, budget, mode);
                match compile_builtin(b, &mut bound, &mut slot_of, budget)? {
                    BuiltinOut::Call(call) => {
                        builtins.push(call);
                        builtin_names.push(b.name.clone());
                    }
                    BuiltinOut::Holds => {}
                    BuiltinOut::Never => return Ok(None),
                }
            }
            Clause::Relation(_) | Clause::Not(_) => {
                return Err(unsupported(
                    budget,
                    format_args!("a relation atom or 'not' needs the rule program frontend"),
                ));
            }
            Clause::Rule(_) => unreachable!("flattened"),
        }
    }
    let mut head = Vec::with_capacity(head_shape.clauses);
    for &c in &f.head {
        match c {
            Clause::Triple(t) => {
                let s = rule_slot(&t.subject, &mut var, terms, budget, mode)?;
                let p = rule_slot(&t.predicate, &mut var, terms, budget, mode)?;
                let o = rule_slot(&t.object, &mut var, terms, budget, mode)?;
                if [s, p, o].contains(&Slot::Any) {
                    return Err(unsupported(
                        budget,
                        format_args!("wildcard in a head triple"),
                    ));
                }
                head.push(CHead::Triple(s, p, o));
            }
            Clause::Builtin(b) => match HeadAction::from_name(&b.name) {
                Some(Ok(action)) => {
                    let mut args = Vec::with_capacity(b.args.len());
                    for argument in &b.args {
                        args.push(rule_slot(argument, &mut var, terms, budget, mode)?);
                    }
                    if args.len() != 3 {
                        return Err(unsupported(
                            budget,
                            format_args!("{} expects 3 arguments", b.name),
                        ));
                    }
                    head.push(CHead::Action(action, args));
                }
                // Jena's tabling directives: every predicate is tabled here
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
            Clause::Relation(_) | Clause::Not(_) => {
                return Err(unsupported(
                    budget,
                    format_args!("a relation atom or 'not' needs the rule program frontend"),
                ));
            }
            Clause::Rule(_) => unreachable!("flattened"),
        }
    }
    if head.is_empty() {
        return Ok(None);
    }
    let nvars = vars.len();
    let rule = CRule {
        name: f.name.clone(),
        nvars,
        atoms,
        builtins,
        head,
    };
    // every head variable must be bound by the body
    let mut bound_vars = vec![false; nvars];
    for a in &rule.atoms {
        for s in [a.s, a.p, a.o] {
            if let Slot::Var(v) = s {
                bound_vars[v] = true;
            }
        }
    }
    for b in &rule.builtins {
        for &v in &b.outputs {
            bound_vars[v] = true;
        }
    }
    let check_head_slot = |s: Slot| -> Result<(), CompileFailure> {
        if let Slot::Var(v) = s
            && !bound_vars[v]
        {
            let name = vars.iter().find(|(_, i)| **i == v).map_or("", |(n, _)| *n);
            return Err(unsupported(
                budget,
                format_args!("head variable ?{name} is not bound by the body"),
            ));
        }
        Ok(())
    };
    for h in &rule.head {
        match h {
            CHead::Triple(s, p, o) => {
                for slot in [*s, *p, *o] {
                    check_head_slot(slot)?;
                }
            }
            CHead::Action(_, args) => {
                for slot in args {
                    check_head_slot(*slot)?;
                }
            }
        }
    }
    // every builtin must become evaluable
    let ranges = vec![(0u32, 0u32); rule.atoms.len()];
    if plan(&rule, &ranges, None).is_none() {
        return Err(unsupported(
            budget,
            format_args!("a builtin's input variables are never bound by the body"),
        ));
    }
    let mut names = vec![String::new(); nvars];
    for (n, &i) in &vars {
        names[i] = (*n).to_owned();
    }
    let info = RuleInfo {
        vars: names,
        builtins: builtin_names,
        line: f.line,
        parsed: f.parsed,
    };
    Ok(Some((rule, info)))
}

/// A body builtin as [`compile_builtin`] compiles it.
enum BuiltinOut {
    Call(CBuiltin),
    /// a test that the textual position decides and that always holds, which is left out
    Holds,
    /// a test that never holds, so the rule never fires
    Never,
}

/// Compile the body builtin `b`, with `bound` the variables bound at its textual
/// position, which it extends by its outputs. `slot` gives the slot of an argument.
fn compile_builtin<'a>(
    b: &'a BuiltinCall,
    bound: &mut HashSet<&'a str>,
    slot: &mut dyn FnMut(&'a Node) -> Result<Slot, CompileFailure>,
    budget: &Arc<Budget>,
) -> Result<BuiltinOut, CompileFailure> {
    let Some(kind) = BuiltinKind::from_name(&b.name) else {
        if let Some(always) = static_bound_test(b, bound) {
            if !always {
                // e.g. `unbound(?x)` after ?x was bound: the rule can never fire
                return Ok(BuiltinOut::Never);
            }
            return Ok(BuiltinOut::Holds);
        }
        return Err(unsupported(
            budget,
            format_args!("unknown or unsupported builtin '{}'", b.name),
        ));
    };
    if !kind.accepts_arity(b.args.len()) {
        return Err(unsupported(
            budget,
            format_args!("{}: wrong number of arguments ({})", b.name, b.args.len()),
        ));
    }
    let mut args = Vec::with_capacity(b.args.len());
    for (i, a) in b.args.iter().enumerate() {
        // noValue: variables not bound at this position act as wildcards
        if kind == BuiltinKind::NoValue
            && let Node::Var(v) = a
            && !bound.contains(v.as_str())
        {
            args.push(Slot::Any);
            continue;
        }
        let s = slot(a)?;
        if s == Slot::Any
            && kind.input_positions(b.args.len()).contains(&i)
            && kind != BuiltinKind::NoValue
        {
            return Err(unsupported(
                budget,
                format_args!("wildcard as input of builtin '{}'", b.name),
            ));
        }
        args.push(s);
    }
    let mut inputs = Vec::with_capacity(args.len());
    for i in kind.input_positions(args.len()) {
        if let Slot::Var(v) = args[i] {
            inputs.push(v);
        }
    }
    let mut outputs = Vec::with_capacity(args.len());
    for i in kind.output_positions(args.len()) {
        if let Slot::Var(v) = args[i] {
            outputs.push(v);
        }
    }
    for (i, a) in b.args.iter().enumerate() {
        if kind.output_positions(b.args.len()).contains(&i)
            && let Node::Var(v) = a
        {
            bound.insert(v.as_str());
        }
    }
    let regex = match (kind, b.args.get(1)) {
        (BuiltinKind::Regex, Some(Node::Const(Term::Literal(l)))) => {
            Some(match BudgetRegex::compile(l.value(), budget)? {
                Some(regex) => regex,
                None => {
                    return Err(unsupported(
                        budget,
                        format_args!("invalid regex '{}'", l.value()),
                    ));
                }
            })
        }
        _ => None,
    };
    Ok(BuiltinOut::Call(CBuiltin {
        origin: 0,
        kind,
        args,
        inputs,
        outputs,
        regex,
    }))
}

/// `bound(?x…)` / `unbound(?x…)` are resolved statically from the textual position.
fn static_bound_test(b: &BuiltinCall, bound: &HashSet<&str>) -> Option<bool> {
    let want = match b.name.as_str() {
        "bound" => true,
        "unbound" => false,
        _ => return None,
    };
    let mut all = true;
    for a in &b.args {
        let is_bound = match a {
            Node::Var(v) => bound.contains(v.as_str()),
            Node::Any => false,
            _ => true,
        };
        all &= is_bound == want;
    }
    Some(all)
}

// ================================================================== planning ===

#[derive(Clone, Copy, Debug)]
pub(crate) enum Step {
    Atom { atom: usize, lo: u32, hi: u32 },
    Builtin(usize),
}

fn slot_bound(s: Slot, bound: &[bool]) -> bool {
    match s {
        Slot::Const(_) => true,
        Slot::Var(v) => bound[v],
        Slot::Any => false,
    }
}

/// Greedy join order: builtins as soon as their inputs are bound, then the atom with
/// the smallest estimated number of matches. `g = None` plans without statistics.
pub(crate) fn plan(rule: &CRule, ranges: &[(u32, u32)], g: Option<&Graph>) -> Option<Vec<Step>> {
    plan_with(rule, ranges, g, None, &[])
}

/// [`plan`] with the variables `prebound` bound before the first step, and atom `first`
/// (if any) as the first step.
pub(crate) fn plan_with(
    rule: &CRule,
    ranges: &[(u32, u32)],
    g: Option<&Graph>,
    first: Option<usize>,
    prebound: &[usize],
) -> Option<Vec<Step>> {
    if rule.atoms.len() == 1 && rule.builtins.is_empty() {
        return Some(vec![Step::Atom {
            atom: 0,
            lo: ranges[0].0,
            hi: ranges[0].1,
        }]);
    }
    let mut bound: smallvec::SmallVec<[bool; 16]> = smallvec::smallvec![false; rule.nvars];
    for &v in prebound {
        bound[v] = true;
    }
    let mut steps = Vec::with_capacity(rule.atoms.len() + rule.builtins.len());
    let mut atoms_left: smallvec::SmallVec<[usize; 8]> = (0..rule.atoms.len()).collect();
    let mut bi_left: smallvec::SmallVec<[usize; 8]> = (0..rule.builtins.len()).collect();
    if let Some(d) = first {
        atoms_left.retain(|i| *i != d);
        let a = &rule.atoms[d];
        for s in [a.s, a.p, a.o] {
            if let Slot::Var(v) = s {
                bound[v] = true;
            }
        }
        steps.push(Step::Atom {
            atom: d,
            lo: ranges[d].0,
            hi: ranges[d].1,
        });
    }
    loop {
        // place builtins whose inputs are bound
        let mut progress = true;
        while progress {
            progress = false;
            bi_left.retain(|j| {
                let b = &rule.builtins[*j];
                if b.inputs.iter().all(|&v| bound[v]) {
                    steps.push(Step::Builtin(*j));
                    for &v in &b.outputs {
                        bound[v] = true;
                    }
                    progress = true;
                    false
                } else {
                    true
                }
            });
        }
        if atoms_left.is_empty() {
            break;
        }
        let best = atoms_left
            .iter()
            .enumerate()
            .map(|(k, &i)| (k, estimate(&rule.atoms[i], &bound, ranges[i], g)))
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(k, _)| k)
            .unwrap();
        let i = atoms_left.remove(best);
        let a = &rule.atoms[i];
        for s in [a.s, a.p, a.o] {
            if let Slot::Var(v) = s {
                bound[v] = true;
            }
        }
        steps.push(Step::Atom {
            atom: i,
            lo: ranges[i].0,
            hi: ranges[i].1,
        });
    }
    bi_left.is_empty().then_some(steps)
}

fn estimate(a: &Atom, bound: &[bool], (lo, hi): (u32, u32), g: Option<&Graph>) -> f64 {
    let (sb, pb, ob) = (
        slot_bound(a.s, bound),
        slot_bound(a.p, bound),
        slot_bound(a.o, bound),
    );
    let Some(g) = g else {
        // no statistics: prefer bound positions
        return 3.0 - (sb as u8 + pb as u8 + ob as u8) as f64;
    };
    if hi <= lo {
        return 0.0;
    }
    let span = g.span(lo, hi) as f64;
    let n = g.fact_count().max(1) as f64;
    let frac = span / n;
    match a.p {
        Slot::Const(p) => {
            let cnt = g.count_p(p, lo, hi) as f64;
            let (ds, dos) = g.pstats(p);
            match (sb, ob) {
                (true, true) => cnt.min(1.0),
                (true, false) => cnt / ds.max(1) as f64,
                (false, true) => cnt / dos.max(1) as f64,
                (false, false) => cnt,
            }
        }
        _ if pb => {
            let per_p = span / g.distinct_predicates() as f64;
            match (sb, ob) {
                (true, true) => 1.0,
                (true, false) => (per_p / 4.0).max(1.0),
                (false, true) => (per_p / 4.0).max(1.0),
                (false, false) => per_p,
            }
        }
        _ => match (sb, ob) {
            (true, true) => (n / g.distinct_subjects() as f64 * frac).max(1.0),
            (true, false) => (n / g.distinct_subjects() as f64 * frac).max(1.0),
            (false, true) => (n / g.distinct_objects() as f64 * frac).max(1.0),
            (false, false) => span * 2.0,
        },
    }
}

/// Which optional graph indexes a plan uses: (by subject, by object).
fn index_needs(rule: &CRule, steps: &[Step]) -> (bool, bool) {
    index_needs_with(rule, steps, &[])
}

/// [`index_needs`] of a plan that starts with the variables `prebound` bound.
pub(crate) fn index_needs_with(rule: &CRule, steps: &[Step], prebound: &[usize]) -> (bool, bool) {
    let mut bound: smallvec::SmallVec<[bool; 16]> = smallvec::smallvec![false; rule.nvars];
    for &v in prebound {
        bound[v] = true;
    }
    let (mut need_s, mut need_o) = (false, false);
    for st in steps {
        match *st {
            Step::Atom { atom, .. } => {
                let a = &rule.atoms[atom];
                if !slot_bound(a.p, &bound) {
                    if slot_bound(a.s, &bound) {
                        need_s = true;
                    } else if slot_bound(a.o, &bound) {
                        need_o = true;
                    }
                }
                for s in [a.s, a.p, a.o] {
                    if let Slot::Var(v) = s {
                        bound[v] = true;
                    }
                }
            }
            Step::Builtin(j) => {
                for &v in &rule.builtins[j].outputs {
                    bound[v] = true;
                }
            }
        }
    }
    (need_s, need_o)
}

// ================================================================ evaluation ===

/// Receives the body of a rule instance: the facts its atoms matched and the facts its
/// builtins read (`listForAll`). Returns false to stop the evaluation.
/// Receives a rule instance: the facts its atoms matched, the facts its builtins read and
/// its bindings, one value per variable of the rule (0 for a variable left unbound).
pub(crate) type Sink<'s> = dyn FnMut(&[Triple], &[Triple], &[u64]) -> bool + 's;

/// Where the first step of a plan reads its candidates when the work is split.
#[derive(Clone)]
pub(crate) enum First<'a> {
    /// derived facts
    Rows(Cands<'a>),
    /// a share of a base-tier scan
    Base(BaseRange),
}

/// Told how many rule instances an evaluation of [`Mode::Existing`] matched since it was
/// last told, every [`VISIT_BATCH`] instances; an error stops the evaluation with it.
pub(crate) type Visit<'s> = dyn Fn(u64) -> anyhow::Result<()> + Sync + 's;

/// The instances an evaluation of [`Mode::Existing`] matches before it tells its
/// [`Visit`].
pub(crate) const VISIT_BATCH: u64 = 1 << 10;

/// What an evaluation emits.
pub(crate) enum Mode<'s> {
    /// heads not in the graph yet (forward chaining)
    New,
    /// heads not in the graph yet, streamed directly to a caller-supplied admission sink
    /// (used for cross-rule deduplication and exact `max_inferred` accounting)
    NewSink {
        sink: &'s mut (dyn FnMut(Triple) -> anyhow::Result<()> + 's),
    },
    /// heads in the graph, each once (the consequences of deleted facts), with what is
    /// told of the instances matched
    Existing { visit: Option<&'s Visit<'s>> },
    /// the instances whose head number `head` is `target`
    Instances {
        head: usize,
        target: Triple,
        sink: &'s mut Sink<'s>,
    },
    /// frontier bindings for existential chase triggers; returning `Ok(false)` stops
    /// evaluation early (e.g. for an empty frontier once one body match is found)
    Frontier {
        sink: &'s mut (dyn FnMut(&[u64]) -> anyhow::Result<bool> + 's),
    },
}

pub(crate) struct Eval<'a> {
    pub g: &'a Graph,
    pub terms: &'a Terms,
    pub rule: &'a CRule,
    pub steps: &'a [Step],
    /// current end of the graph (visible state for noValue / list access)
    pub end: u32,
    pub abort: &'a AtomicBool,
    pub cancel: Option<&'a AtomicBool>,
    pub out: Vec<Triple>,
    pub max_out: usize,
    ticks: u32,
    pub mode: Mode<'a>,
    /// Only full implicit-read replays need actual-instance delta admission.
    delta_since: Option<u32>,
    /// The current explicit atom path consumed a fact from that delta.
    matched_delta: bool,
    /// for the rule's trace line: the rows visited, the facts matched, the head probes
    /// and the delta probes
    pub stats: [u64; 4],
    /// facts matched by the atoms of the current partial instance ([`Mode::Instances`])
    trail: smallvec::SmallVec<[Triple; 4]>,
    /// facts read by builtins of the current partial instance ([`Mode::Instances`])
    pub implicit: smallvec::SmallVec<[Triple; 2]>,
    stop: bool,
    /// the head [`ahead`](Self::ahead) probed for the current candidate, and whether it
    /// is known
    probed: Option<(Triple, bool)>,
    /// the heads probed by [`ahead`](Self::ahead) that an instance used
    probes_used: u64,
    /// heads emitted so far ([`Mode::New`] and [`Mode::Existing`]), so that each goes
    /// out once
    seen: FxHashSet<Triple>,
    /// the first error of this evaluation
    pub err: Option<anyhow::Error>,
    /// the instances matched and not yet told ([`Mode::Existing`])
    pub visits: u64,
    /// per plan step: the base-tier blocks it read last, made at the first read of the
    /// base tier (most evaluations of a backward search read none)
    memos: Vec<Memo>,
    /// per plan step: the base-tier facts of its recent lookups with few results, made at
    /// the first such lookup; unused when the base tier remembers lookups itself
    looked: Vec<FxHashMap<Triple, std::rc::Rc<[Triple]>>>,
    /// per plan step: a buffer for the facts of a lookup
    scratch: Vec<Vec<Triple>>,
    /// the base-tier blocks builtins read last
    bmemo: Memo,
    /// the members of the RDF lists builtins read
    lists: FxHashMap<u64, Option<Arc<[u64]>>>,
    /// when set, read RDF lists only from explicit (`base` and flagged) rows
    explicit_lists: bool,
    /// when set, override the members of listed heads (used to share precomputed explicit
    /// list views across preparation, backward proof, and replay)
    list_override: Option<&'a FxHashMap<u64, Option<Arc<[u64]>>>>,
    /// stop at this plan step and keep the bindings instead, up to this many
    pub collect_at: Option<(usize, usize)>,
    pub collected: Vec<Vec<u64>>,
    /// stop, as an abort does, once this passes (explanations only)
    deadline: Option<std::time::Instant>,
    // The OWL value evaluator polls an owned cancellation callback.
    swrl_cancel: Option<&'a Arc<AtomicBool>>,
    /// the heap of the buffers and caches above, charged to the run's budget
    held: Option<Held>,
    /// the run's budget, which `held` charges once the evaluation charges anything
    budget: &'a Arc<Budget>,
    /// of `held`: the remembered lookups and lists
    cached: usize,
    /// whether the graph has any dead derived rows (immutable during evaluation)
    has_dead: bool,
    /// single triple head eligible for [`probe_ahead`](Self::probe_ahead)
    ahead_head: Option<[Slot; 3]>,
    /// per-step bitmask (steps `< 64`) of cached [`probe_ahead`](Self::probe_ahead) results
    ahead_known: u64,
    /// per-step bitmask (steps `< 64`) of steps where [`probe_ahead`](Self::probe_ahead) applies
    ahead_eligible: u64,
    /// last non-`sameAs` head triple processed in [`Mode::New`]: already known in `g` or
    /// already in `seen`, so an identical consecutive head is a no-op
    last_head: Option<Triple>,
    /// In emission order, a head and its bindings. Kept only for runs that
    /// retain derivations and only until the merge resolves duplicate heads.
    capture: Option<Vec<u64>>,
    /// predicates already symmetrically closed through `end` for this guarded symmetric
    /// rule, whose variable-predicate edge scans can be skipped
    skip_sym: Option<&'a FxHashSet<u64>>,
}

/// Lookups in the base tier with at most this many facts are remembered by the step that
/// made them, so that later candidates with the same bindings do not read the index
/// again.
const REMEMBER_FACTS: usize = 64;
/// Lookups a step remembers before it forgets them all.
const REMEMBER_LOOKUPS: usize = 4096;
/// The bytes of one remembered lookup or list besides its facts: its map entry, with
/// the table's load, and the shared slice's counts.
const REMEMBERED_ENTRY: usize = 64;
const TRIPLE: usize = std::mem::size_of::<Triple>();

impl Drop for Eval<'_> {
    fn drop(&mut self) {
        if let Some(b) = self.g.base() {
            b.add_scans(self.memos.iter().map(|m| m.scans).sum::<u64>() + self.bmemo.scans);
        }
    }
}

impl<'a> Eval<'a> {
    /// The charges of the evaluation's buffers, made at the first one: most evaluations
    /// of a backward search charge nothing, and a holder shares the budget's count.
    #[inline]
    fn held(&mut self) -> &mut Held {
        let budget = self.budget;
        self.held.get_or_insert_with(|| Held::new(budget))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new(
        g: &'a Graph,
        terms: &'a Terms,
        rule: &'a CRule,
        steps: &'a [Step],
        end: u32,
        abort: &'a AtomicBool,
        cancel: Option<&'a AtomicBool>,
        max_out: usize,
        mode: Mode<'a>,
        budget: &'a Arc<Budget>,
    ) -> Eval<'a> {
        let has_dead = g.dead_rows() > 0;
        let ahead_head = if matches!(mode, Mode::New)
            && let [CHead::Triple(s, p, o)] = rule.head.as_slice()
            && !g
                .equiv()
                .is_some_and(|eq| *p == Slot::Const(eq.same_as_id()) || matches!(*p, Slot::Var(_)))
        {
            Some([*s, *p, *o])
        } else {
            None
        };
        Eval {
            held: None,
            budget,
            cached: 0,
            has_dead,
            ahead_head,
            ahead_known: 0,
            ahead_eligible: 0,
            last_head: None,
            capture: None,
            skip_sym: None,
            g,
            terms,
            rule,
            steps,
            end,
            abort,
            cancel,
            out: Vec::new(),
            max_out,
            ticks: 0,
            mode,
            delta_since: None,
            matched_delta: false,
            stats: [0; 4],
            trail: smallvec::SmallVec::new(),
            implicit: smallvec::SmallVec::new(),
            stop: false,
            probed: None,
            probes_used: 0,
            seen: FxHashSet::default(),
            err: None,
            visits: 0,
            memos: Vec::new(),
            looked: Vec::new(),
            scratch: Vec::new(),
            bmemo: Memo::default(),
            lists: FxHashMap::default(),
            explicit_lists: false,
            list_override: None,
            collect_at: None,
            collected: Vec::new(),
            deadline: None,
            swrl_cancel: None,
        }
    }

    /// Stop the evaluation, as an abort does, once `deadline` passes. The clock is read
    /// with the abort flag, every 1,024 steps.
    pub(crate) fn set_deadline(&mut self, deadline: Option<std::time::Instant>) {
        self.deadline = deadline;
    }

    /// Read RDF lists only from explicit (`base` and flagged) rows, ignoring unflagged
    /// derived list rows (such as removed list triples held as deletion candidates).
    pub(crate) fn set_explicit_lists(&mut self, explicit: bool) {
        self.explicit_lists = explicit;
    }

    /// Override the members of RDF list heads present in `map`.
    pub(crate) fn set_list_override(
        &mut self,
        map: Option<&'a FxHashMap<u64, Option<Arc<[u64]>>>>,
    ) {
        self.list_override = map;
    }

    /// Read the base tier's remembered lookups through `memo`, the blocks a caller's
    /// earlier evaluations read last (see [`take_memo`](Self::take_memo)).
    pub fn lend_memo(&mut self, memo: Memo) {
        self.bmemo = memo;
    }

    /// The memo lent with [`lend_memo`](Self::lend_memo), its scans counted.
    pub fn take_memo(&mut self) -> Memo {
        let mut memo = std::mem::take(&mut self.bmemo);
        if let Some(b) = self.g.base() {
            b.add_scans(memo.scans);
        }
        memo.scans = 0;
        memo
    }

    /// The members of the RDF list at `head` among the visible rows, or `None` when it
    /// is not a well-formed list. A failed read records its error, stops the evaluation
    /// and gives `None`, so a caller that acts on `None` checks [`Self::stopped`].
    pub fn list(&mut self, head: u64) -> Option<Arc<[u64]>> {
        if let Some(ov) = self.list_override
            && let Some(l) = ov.get(&head)
        {
            #[cfg(test)]
            self.g.list_probe.record_list_override_hit();
            return l.clone();
        }
        if let Some(l) = self.lists.get(&head) {
            return l.clone();
        }
        let (g, t) = (self.g, self.terms);
        let read = if self.explicit_lists {
            g.list_explicit(
                &mut self.bmemo,
                head,
                t.rdf_first,
                t.rdf_rest,
                t.rdf_nil,
                self.end,
            )
        } else {
            g.list(
                &mut self.bmemo,
                head,
                t.rdf_first,
                t.rdf_rest,
                t.rdf_nil,
                self.end,
            )
        };
        let l = match read {
            Ok(l) => l.map(Arc::<[u64]>::from),
            Err(e) => {
                self.fail_read(e);
                return None;
            }
        };
        if self.lists.len() >= REMEMBER_LOOKUPS {
            self.forget();
        }
        let bytes = l.as_ref().map_or(0, |m| m.len() * 8 + 16) + REMEMBERED_ENTRY;
        if let Err(e) = self.held().try_grow(bytes) {
            self.fail(e);
            return None;
        }
        self.cached += bytes;
        self.lists.insert(head, l.clone());
        l
    }

    /// Forget the remembered lookups and lists, releasing their charge.
    fn forget(&mut self) {
        for l in &mut self.looked {
            l.clear();
        }
        self.lists.clear();
        let cached = self.cached;
        self.held().shrink(cached);
        self.cached = 0;
    }

    /// Stop the evaluation with a memory error (the first one is kept), and the other
    /// threads of the iteration with it.
    pub fn fail(&mut self, e: BudgetFailure) {
        let e = e.with_context(format!(" (rule '{}')", self.rule.name));
        self.err.get_or_insert(e.into());
        self.stop = true;
        self.abort.store(true, Ordering::Relaxed);
    }

    /// Stop on an error of a base-tier read.
    fn fail_read(&mut self, e: anyhow::Error) {
        self.err
            .get_or_insert_with(|| e.context("reading the input graphs"));
        self.stop = true;
        self.abort.store(true, Ordering::Relaxed);
    }

    pub(crate) fn swrl_limits(&self) -> sparkles_owl::classify::Limits {
        let mut limits = sparkles_owl::classify::Limits {
            deadline: self.deadline,
            ..Default::default()
        };
        if let Some(cancel) = self.swrl_cancel {
            let flag = cancel.clone();
            limits.cancelled = Some(Arc::new(move || flag.load(Ordering::Relaxed)));
        }
        limits
    }

    pub(crate) fn check_builtin(&self) -> anyhow::Result<()> {
        if self.abort.load(Ordering::Relaxed) {
            anyhow::bail!("another reasoning worker stopped");
        }
        if self.cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            anyhow::bail!("reasoning cancelled");
        }
        if self
            .deadline
            .is_some_and(|d| std::time::Instant::now() >= d)
        {
            anyhow::bail!("reasoning passed its deadline");
        }
        Ok(())
    }

    pub(crate) fn fail_builtin(&mut self, e: anyhow::Error) {
        self.stop = true;
        // A peer may already have exceeded an inferred or memory limit.
        // Only the worker that initiated the stop reports a built-in error.
        if !self.abort.swap(true, Ordering::Relaxed) {
            self.err.get_or_insert(e);
        }
    }

    /// Count a matched instance of [`Mode::Existing`], and tell the batch; false when
    /// that fails, and the evaluation stops with the error.
    #[inline]
    fn visited(&mut self) -> bool {
        self.visits += 1;
        if self.visits < VISIT_BATCH {
            return true;
        }
        let Mode::Existing { visit: Some(v) } = self.mode else {
            return true;
        };
        match v(std::mem::take(&mut self.visits)) {
            Ok(()) => true,
            Err(e) => {
                self.err.get_or_insert(e);
                self.stop = true;
                self.abort.store(true, Ordering::Relaxed);
                false
            }
        }
    }

    /// Add a candidate to the output, charging the buffer's growth first (the new
    /// allocation while the old one is alive); false when it does not fit, and the
    /// evaluation stops.
    pub fn push_out(&mut self, t: Triple) -> bool {
        if let Mode::NewSink { sink } = &mut self.mode {
            if let Err(e) = sink(t) {
                self.err.get_or_insert(e);
                self.stop = true;
                self.abort.store(true, Ordering::Relaxed);
                return false;
            }
            return true;
        }
        let cap = self.out.capacity();
        if self.out.len() == cap {
            let next = (cap * 2).max(64);
            if let Err(e) = self.held().try_grow(next * TRIPLE) {
                self.fail(e);
                return false;
            }
            self.out.reserve_exact(next - self.out.len());
            // the old buffer is freed
            self.held().shrink(cap * TRIPLE);
            let spare = self.out.capacity() - next;
            if let Err(error) = self.held().grow(spare * TRIPLE) {
                self.fail(error);
                return false;
            }
        }
        self.out.push(t);
        true
    }

    /// Whether `t` was not emitted yet, remembering it; the set's growth is charged
    /// first. `None` when it does not fit, and the evaluation stops.
    fn see(&mut self, t: Triple) -> Option<bool> {
        let (cap, len) = (self.seen.capacity(), self.seen.len());
        if len == cap {
            let next = table_bytes(table_grown(cap, len, 1), TRIPLE);
            if let Err(e) = self.held().try_grow(next) {
                self.fail(e);
                return None;
            }
            self.seen.reserve(1);
            self.held().shrink(table_bytes(cap, TRIPLE) + next);
            let cap = self.seen.capacity();
            if let Err(error) = self.held().grow(table_bytes(cap, TRIPLE)) {
                self.fail(error);
                return None;
            }
        }
        Some(self.seen.insert(t))
    }

    /// The candidates, with the charge of their buffer.
    pub fn take_out(&mut self) -> (Vec<Triple>, Held) {
        let out = std::mem::take(&mut self.out);
        let held = self.held().split(out.capacity() * TRIPLE);
        (out, held)
    }

    /// Whether `t` is among the visible facts.
    pub fn holds(&mut self, t: &Triple) -> bool {
        let g = self.g;
        match g.try_holds_before(&mut self.bmemo, t, self.end) {
            Ok(yes) => yes,
            Err(e) => {
                self.fail_read(e);
                false
            }
        }
    }

    /// Whether no visible fact matches the pattern. A failed read records its error, stops
    /// the evaluation and gives false, so that a rule never fires on a fact it could not
    /// look up.
    pub fn absent(&mut self, s: Option<u64>, p: Option<u64>, o: Option<u64>) -> bool {
        let g = self.g;
        match g.exists(&mut self.bmemo, s, p, o, self.end) {
            Ok(found) => !found,
            Err(e) => {
                self.fail_read(e);
                false
            }
        }
    }

    /// Whether a visible fact of the relation with key `key` has the first column `c0`
    /// (any when `None`) and a tail that equals `cols` where `cols` is not 0, the value of
    /// a wildcard. Relation facts are derived, so only the derived tier is read.
    pub fn tail_exists(&mut self, c0: Option<u64>, key: u64, cols: &[u64]) -> bool {
        let (g, t) = (self.g, self.terms);
        g.cands(c0, Some(key), None, 0, self.end).iter().any(|r| {
            if !g.alive(r) {
                return false;
            }
            let f = g.triple(r);
            if f[1] != key || c0.is_some_and(|c| c != f[0]) {
                return false;
            }
            t.tail(f[2]).is_some_and(|(k, tail)| {
                let mut n = 0;
                let same = k == key
                    && tail.zip(cols).all(|(v, &c)| {
                        n += 1;
                        c == 0 || v == c
                    });
                same && n == cols.len()
            })
        })
    }

    /// Whether the evaluation has stopped, for good.
    #[inline]
    pub fn stopped(&self) -> bool {
        self.stop
    }

    /// Whether the evaluation reports rule instances (and so tracks their bodies).
    #[inline]
    pub fn collecting(&self) -> bool {
        matches!(self.mode, Mode::Instances { .. })
    }

    #[inline]
    pub fn val(&self, s: Slot, b: &[u64]) -> u64 {
        match s {
            Slot::Var(v) => b[v],
            Slot::Const(c) => c,
            Slot::Any => 0,
        }
    }

    #[inline]
    fn opt(&self, s: Slot, b: &[u64]) -> Option<u64> {
        match self.val(s, b) {
            0 => None,
            x => Some(x),
        }
    }

    /// Whether the evaluation stops. The flags are read once in 1024 calls, and a flag
    /// seen set stops the evaluation for good, so that every enclosing loop of a join
    /// returns at its next candidate. Without that, each outer candidate ran up to 1024
    /// more inner candidates before the next read, and a cancelled join went on for a
    /// large share of its full length.
    #[inline(always)]
    fn aborted(&mut self) -> bool {
        if self.stop {
            return true;
        }
        self.ticks = self.ticks.wrapping_add(1);
        if self.ticks & 0x3FF == 0 && self.check_abort() {
            return true;
        }
        self.out.len() > self.max_out
    }

    #[cold]
    #[inline(never)]
    fn check_abort(&mut self) -> bool {
        if self.abort.load(Ordering::Relaxed)
            || self.cancel.is_some_and(|c| c.load(Ordering::Relaxed))
        {
            self.stop = true;
            return true;
        }
        // a passed deadline stops every enclosing scan at once, not one 1,024 steps on
        if self
            .deadline
            .is_some_and(|d| std::time::Instant::now() >= d)
        {
            self.stop = true;
            return true;
        }
        false
    }

    /// Run the plan from step `k`; for `k == 0` with an atom, `first` overrides its
    /// candidates (used to split work across threads).
    pub fn run(&mut self, k: usize, b: &mut [u64], first: Option<First<'_>>) {
        if let Some((d, cap)) = self.collect_at
            && d == k
        {
            if self.collected.len() < cap {
                // the bindings and their slot, with room for the vector's doubling
                if let Err(e) = self
                    .held()
                    .try_grow(b.len() * 8 + 2 * size_of::<Vec<u64>>())
                {
                    self.fail(e);
                    return;
                }
                self.collected.push(b.to_vec());
            } else {
                self.stop = true;
            }
            return;
        }
        if k == self.steps.len() {
            self.emit(b);
            return;
        }
        match self.steps[k] {
            Step::Atom { atom, lo, hi } => {
                let a = &self.rule.atoms[atom];
                let (s, p, o) = (self.opt(a.s, b), self.opt(a.p, b), self.opt(a.o, b));
                if first.is_none()
                    && matches!(a.p, Slot::Var(_))
                    && let Some(pred) = p
                    && self.skip_sym.is_some_and(|skip| skip.contains(&pred))
                {
                    return;
                }
                match first {
                    Some(First::Rows(c)) => self.rows(k, atom, b, c),
                    Some(First::Base(r)) => self.base_facts(k, atom, b, Some(&r), [s, p, o]),
                    None => {
                        let c = self.g.cands(s, p, o, lo, hi);
                        let base = self.g.reads_base(lo, hi);
                        if base && self.rows_first(c.len(), [s, p, o]) {
                            let (head, rest) = c.split_at(ROWS_FIRST);
                            self.rows(k, atom, b, head);
                            if self.stop {
                                return;
                            }
                            self.base_facts(k, atom, b, None, [s, p, o]);
                            if self.stop {
                                return;
                            }
                            self.rows(k, atom, b, rest);
                            return;
                        }
                        if base {
                            self.base_facts(k, atom, b, None, [s, p, o]);
                            if self.stop {
                                return;
                            }
                        }
                        self.rows(k, atom, b, c);
                    }
                }
            }
            Step::Builtin(j) => crate::builtins::eval(self, j, k, b),
        }
    }

    /// Whether a backward search reads the first [`ROWS_FIRST`] of an atom's in-memory
    /// candidates before its facts in the base tier, and the other candidates after them:
    /// when there are some, and the base tier's lookup is long. The facts of the inferred
    /// graph share the input graphs' permutations, so a lookup without a bound subject can
    /// read many blocks of the store's own inferences to find few input facts, or none,
    /// while the derived tier often holds an instance that proves the head at once. The
    /// bound keeps a search from exploring a large derived relation, whose instances may
    /// all depend on the fact being proved, before an explicit fact that proves it. A
    /// search explores every instance before it calls a fact unprovable, so the order
    /// changes how soon it stops and never its answer. Rules evaluated forward keep the
    /// base tier first, the order of their output.
    #[inline]
    fn rows_first(&self, rows: usize, [s, p, o]: [Option<u64>; 3]) -> bool {
        rows > 0
            && self.collecting()
            && self
                .g
                .base()
                .is_some_and(|b| b.lookups().is_some() && b.blocks(s, p, o) > 1)
    }

    /// Match the atom of step `k` against derived facts, in ascending id order, which the
    /// order of first derivation of the heads follows.
    fn rows(&mut self, k: usize, atom: usize, b: &mut [u64], cands: Cands<'_>) {
        // one candidate has no probe to overlap, and a later check that rejects it would
        // leave its probe unused
        if cands.len() > 1
            && let Some(head) = self.probe_ahead(k, atom, b)
        {
            self.rows_ahead(k, atom, b, cands, head);
            return;
        }
        cands.try_each(|row| self.row(k, atom, b, row));
    }

    /// One candidate of [`rows`](Self::rows); false when the evaluation stops.
    #[inline(always)]
    fn row(&mut self, k: usize, atom: usize, b: &mut [u64], row: u32) -> bool {
        if self.aborted() {
            return false;
        }
        self.stats[0] += 1;
        if !self.has_dead || self.g.alive(row) {
            let t = self.g.triple(row);
            self.fact(k, atom, b, t);
        }
        true
    }

    /// The rule's head when the candidates of atom `atom`, step `k` of the plan, can probe
    /// their heads ahead of the rest of the plan: forward chaining with no delta to admit
    /// and no bindings to collect, one triple head, every variable of the head bound once
    /// the atom matches a fact under the bindings `b`, at least one of them by the atom,
    /// and the later steps atoms and builtins whose variables are all bound, which only
    /// check the instance, such as `prp-symp`'s lookup of its symmetric property and its
    /// `notLiteral` of the new subject. A later step that binds a
    /// variable can join each candidate with many facts or with none, and a head probed
    /// for a candidate it rejects is a probe the evaluation would not make. A probe only
    /// reads the graph, which no evaluation changes, so its answer is the same whenever
    /// it is asked.
    fn probe_ahead(&mut self, k: usize, atom: usize, b: &[u64]) -> Option<[Slot; 3]> {
        #[cfg(test)]
        if AHEAD_OFF.load(Ordering::Relaxed) {
            return None;
        }
        let head = self.ahead_head?;
        if self.delta_since.is_some() || self.collect_at.is_some() {
            return None;
        }
        if k < 64 {
            let bit = 1u64 << k;
            if self.ahead_known & bit != 0 {
                return (self.ahead_eligible & bit != 0).then_some(head);
            }
            let ok = self.probe_ahead_uncached(k, atom, b, head);
            self.ahead_known |= bit;
            if ok {
                self.ahead_eligible |= bit;
            }
            return ok.then_some(head);
        }
        self.probe_ahead_uncached(k, atom, b, head).then_some(head)
    }

    fn probe_ahead_uncached(&self, k: usize, atom: usize, b: &[u64], head: [Slot; 3]) -> bool {
        let a = &self.rule.atoms[atom];
        let by_atom = |v: usize| [a.s, a.p, a.o].contains(&Slot::Var(v));
        let bound = |x: Slot| !matches!(x, Slot::Var(v) if b[v] == 0 && !by_atom(v));
        for step in &self.steps[k + 1..] {
            let checks = match *step {
                Step::Atom { atom, .. } => {
                    let l = &self.rule.atoms[atom];
                    [l.s, l.p, l.o].into_iter().all(bound)
                }
                Step::Builtin(j) => self.rule.builtins[j].args.iter().all(|&x| bound(x)),
            };
            if !checks {
                return false;
            }
        }
        let mut new = false;
        for x in head {
            if let Slot::Var(v) = x
                && b[v] == 0
            {
                if !by_atom(v) {
                    return false;
                }
                new = true;
            }
        }
        new
    }

    /// [`rows`](Self::rows) for an atom whose candidates [`probe_ahead`](Self::probe_ahead)
    /// allows: they go in groups of [`AHEAD`].
    fn rows_ahead(
        &mut self,
        k: usize,
        atom: usize,
        b: &mut [u64],
        cands: Cands<'_>,
        head: [Slot; 3],
    ) {
        let mut ids = [0u32; AHEAD];
        let mut n = 0;
        // one candidate at a time once a group's checks reject most of its probed heads,
        // or its heads repeat so that few probes were made: the group then only adds work
        let mut plain = false;
        let go = cands.try_each(|row| {
            if plain {
                return self.row(k, atom, b, row);
            }
            ids[n] = row;
            n += 1;
            if n < AHEAD {
                return true;
            }
            n = 0;
            let used = self.probes_used;
            let (go, matched, probes) = self.ahead(k, atom, b, &ids, head);
            plain = 2 * self.probes_used.wrapping_sub(used) < u64::from(matched)
                || 4 * probes < matched;
            go
        });
        if go && n > 0 {
            self.ahead(k, atom, b, &ids[..n], head);
        }
    }

    /// A group of candidates of [`rows`](Self::rows): the heads of the ones that match the
    /// atom are formed and probed in the triple index one after another, so that the
    /// cache misses of the probes overlap instead of each waiting for the evaluation of
    /// the candidate before, and then every candidate is evaluated in order as `rows`
    /// would, its head's probe answered from the group. Returns false when the evaluation
    /// stops, the number of candidates that matched the atom and the number of probes.
    fn ahead(
        &mut self,
        k: usize,
        atom: usize,
        b: &mut [u64],
        ids: &[u32],
        [hs, hp, ho]: [Slot; 3],
    ) -> (bool, u32, u32) {
        debug_assert!(ids.len() <= AHEAD);
        #[cfg(test)]
        AHEAD_GROUPS.fetch_add(1, Ordering::Relaxed);
        let g = self.g;
        let a = &self.rule.atoms[atom];
        let has_dead = self.has_dead;
        let check_hidden = !matches!(a.p, Slot::Const(_));
        let has_equiv = g.equiv().is_some();
        let mut heads = [[0u64; 3]; AHEAD];
        // the candidates that match the atom, and of those the ones whose head is known
        let (mut matched, mut known) = (0u32, 0u32);
        for (i, &row) in ids.iter().enumerate() {
            if has_dead && !g.alive(row) {
                continue;
            }
            let t = g.triple(row);
            if check_hidden && g.is_hidden(t[1]) {
                continue;
            }
            let mut newly = [usize::MAX; 3];
            let mut n = 0;
            if unify(a.s, t[0], b, &mut newly, &mut n)
                && unify(a.p, t[1], b, &mut newly, &mut n)
                && unify(a.o, t[2], b, &mut newly, &mut n)
            {
                let h = [self.val(hs, b), self.val(hp, b), self.val(ho, b)];
                heads[i] = if has_equiv { g.equiv_canonical(h) } else { h };
                matched |= 1 << i;
            }
            for &v in &newly[..n] {
                b[v] = 0;
            }
        }
        // a head equal to the one probed before it takes that answer: a scan whose heads
        // repeat, such as `rdf1`'s, probes each run of them once
        let mut last: Option<(Triple, bool)> = self.last_head.map(|h| (h, true));
        let mut probes = 0;
        for (i, t) in heads.iter().enumerate().take(ids.len()) {
            if matched & (1 << i) == 0 {
                continue;
            }
            let is = match last {
                Some((h, is)) if h == *t => is,
                _ => {
                    probes += 1;
                    g.known(t)
                }
            };
            last = Some((*t, is));
            if is {
                known |= 1 << i;
            }
        }
        // The leaf shortcut emits only heads. Capturing a derivation needs
        // the bindings installed by row(), which can reuse the probes below.
        if self.capture.is_none() && k + 1 == self.steps.len() {
            for (i, _) in ids.iter().enumerate() {
                if self.aborted() {
                    return (false, matched.count_ones(), probes);
                }
                self.stats[0] += 1;
                let bit = 1u32 << i;
                if matched & bit == 0 {
                    continue;
                }
                self.stats[1] += 1;
                self.stats[2] += 1;
                self.probes_used = self.probes_used.wrapping_add(1);
                let t = heads[i];
                if known & bit != 0 || self.last_head == Some(t) {
                    self.last_head = Some(t);
                    continue;
                }
                match self.see(t) {
                    Some(true) => {
                        self.last_head = Some(t);
                        if !self.push_out(t) {
                            return (false, matched.count_ones(), probes);
                        }
                    }
                    Some(false) => {
                        self.last_head = Some(t);
                    }
                    None => return (false, matched.count_ones(), probes),
                }
            }
            return (true, matched.count_ones(), probes);
        }
        for (i, &row) in ids.iter().enumerate() {
            self.probed = (matched & (1 << i) != 0).then(|| (heads[i], known & (1 << i) != 0));
            if !self.row(k, atom, b, row) {
                self.probed = None;
                return (false, matched.count_ones(), probes);
            }
        }
        self.probed = None;
        (true, matched.count_ones(), probes)
    }

    /// Match the atom of step `k` against the base tier, or a share of its scan.
    fn base_facts(
        &mut self,
        k: usize,
        atom: usize,
        b: &mut [u64],
        r: Option<&BaseRange>,
        [s, p, o]: [Option<u64>; 3],
    ) {
        let g: &'a Graph = self.g;
        let Some(base) = g.base() else { return };
        if r.is_none() && base.lookups().is_some() && self.collecting() {
            // the tier remembers its lookups, and the evaluations of a backward search
            // are short: they read the tier's lookups directly, with one memo for every
            // step
            let mut memo = std::mem::take(&mut self.bmemo);
            let res = base.for_each_with(&mut memo, s, p, o, |t| {
                if !g.base_triple_visible(&t) {
                    return true;
                }
                if self.aborted() {
                    return false;
                }
                self.fact(k, atom, b, t);
                !self.stop
            });
            // a nested lookup may have put its memo back meanwhile: its scans count
            memo.scans += self.bmemo.scans;
            self.bmemo = memo;
            if let Err(e) = res {
                self.err
                    .get_or_insert_with(|| e.context("reading the input graphs"));
                self.stop = true;
            }
            return;
        }
        if self.memos.is_empty() {
            self.memos.resize_with(self.steps.len(), Memo::default);
        }
        if self.looked.is_empty() {
            self.looked
                .resize_with(self.steps.len(), FxHashMap::default);
            self.scratch.resize_with(self.steps.len(), Vec::new);
        }
        let key = [s.unwrap_or(0), p.unwrap_or(0), o.unwrap_or(0)];
        if r.is_none()
            && let Some(facts) = self.looked[k].get(&key).cloned()
        {
            for &t in facts.iter() {
                if self.aborted() {
                    return;
                }
                self.fact(k, atom, b, t);
            }
            return;
        }
        let mut memo = std::mem::take(&mut self.memos[k]);
        // the facts of a lookup, while they are few
        let mut few = std::mem::take(&mut self.scratch[k]);
        few.clear();
        // whether the lookup has too many facts to remember (a share of a scan is not
        // remembered)
        let mut many = r.is_some();
        let mut each = |t: Triple| {
            if !g.base_triple_visible(&t) {
                return true;
            }
            if self.aborted() {
                return false;
            }
            if !many {
                if few.len() < REMEMBER_FACTS {
                    few.push(t);
                } else {
                    many = true;
                }
            }
            self.fact(k, atom, b, t);
            !self.stop
        };
        let res = match r {
            Some(r) => base.for_range(&mut memo, r, s, p, o, &mut each),
            None => base.for_each_with(&mut memo, s, p, o, &mut each),
        };
        self.memos[k] = memo;
        match res {
            Ok(true) if !many => {
                if self.looked[k].len() >= REMEMBER_LOOKUPS {
                    self.forget();
                }
                let bytes = few.len() * TRIPLE + 16 + REMEMBERED_ENTRY;
                match self.held().try_grow(bytes) {
                    Ok(()) => {
                        self.cached += bytes;
                        self.looked[k].insert(key, few.as_slice().into());
                    }
                    Err(e) => self.fail(e),
                }
            }
            Ok(_) => {}
            Err(e) => {
                self.err
                    .get_or_insert_with(|| e.context("reading the input graphs"));
                self.stop = true;
            }
        }
        self.scratch[k] = few;
    }

    /// Unify the atom of step `k` with fact `t` and continue.
    #[inline]
    fn fact(&mut self, k: usize, atom: usize, b: &mut [u64], t: Triple) {
        let a = &self.rule.atoms[atom];
        if !matches!(a.p, Slot::Const(_)) && self.g.is_hidden(t[1]) {
            return;
        }
        let mut newly = [usize::MAX; 3];
        let mut n = 0;
        let ok = unify(a.s, t[0], b, &mut newly, &mut n)
            && unify(a.p, t[1], b, &mut newly, &mut n)
            && unify(a.o, t[2], b, &mut newly, &mut n);
        if ok {
            self.stats[1] += 1;
            let previous_delta = self.matched_delta;
            if self.delta_since.is_some() {
                self.stats[3] += 1;
                if !self.matched_delta {
                    self.matched_delta = self.delta_fact(&t);
                }
            }
            let leaf = k + 1 == self.steps.len() && self.collect_at.is_none();
            if self.collecting() {
                self.trail.push(t);
                if leaf {
                    self.emit(b);
                } else {
                    self.run(k + 1, b, None);
                }
                self.trail.pop();
            } else if leaf {
                self.emit(b);
            } else {
                self.run(k + 1, b, None);
            }
            self.matched_delta = previous_delta;
        }
        for &v in &newly[..n] {
            b[v] = 0;
        }
    }

    /// Continue with a variable bound to the term `value`, or, when the output is already
    /// bound, only if it is that very term. Unlike [`Self::bind_and_continue`], a bound
    /// output that is a different term with the same SPARQL value does not match, which
    /// is what a builtin whose output names one term, such as `canonicalValue`, needs.
    pub fn bind_term_and_continue(&mut self, slot: Slot, value: u64, k: usize, b: &mut [u64]) {
        if self.aborted() {
            return;
        }
        match slot {
            Slot::Var(v) if b[v] == 0 => {
                b[v] = value;
                self.run(k + 1, b, None);
                b[v] = 0;
            }
            s => {
                if s == Slot::Any || self.val(s, b) == value {
                    self.run(k + 1, b, None);
                }
            }
        }
    }

    /// Continue with a variable bound to `value` (or check it if already bound).
    pub fn bind_and_continue(&mut self, slot: Slot, value: u64, k: usize, b: &mut [u64]) {
        // a builtin that binds many values, such as `listMember`, calls this for each, and
        // its loop ends with the evaluation
        if self.aborted() {
            return;
        }
        match slot {
            Slot::Var(v) if b[v] == 0 => {
                b[v] = value;
                self.run(k + 1, b, None);
                b[v] = 0;
            }
            s => {
                let cur = self.val(s, b);
                if s == Slot::Any
                    || cur == value
                    || crate::builtins::same_value(self.terms, cur, value)
                {
                    self.run(k + 1, b, None);
                }
            }
        }
    }

    /// An actual matched fact belongs to the current replay's delta. The base
    /// tier is wholly old unless the range includes it, matching Graph's ranges.
    fn delta_fact(&self, t: &Triple) -> bool {
        self.delta_since.is_some_and(|since| {
            self.g
                .position(t)
                .map_or_else(|| self.g.reads_base(since, self.end), |row| row >= since)
        })
    }

    /// Whether head `t` is known: the answer of [`ahead`](Self::ahead)'s probe when it
    /// probed this head for the current candidate, and a probe otherwise.
    #[inline]
    fn known_head(&mut self, t: &Triple) -> bool {
        match self.probed {
            Some((h, known)) if h == *t => {
                self.stats[2] += 1;
                self.probes_used = self.probes_used.wrapping_add(1);
                known
            }
            _ => self.probe_known(t),
        }
    }

    /// [`Graph::known`], counted for the rule's trace line.
    #[inline]
    fn probe_known(&mut self, t: &Triple) -> bool {
        self.stats[2] += 1;
        self.g.known(t)
    }

    fn replay_consumed_delta(&mut self, bindings: &[u64]) -> bool {
        if self.matched_delta {
            return true;
        }
        let rule = self.rule;
        for (builtin, read) in implicit_fact_builtins(rule) {
            let head = self.val(builtin.args[0], bindings);
            let subject = self.val(read.s, bindings);
            let predicate = self.val(read.p, bindings);
            if let Some(members) = self.list(head) {
                for &member in members.iter() {
                    if self.aborted() {
                        return false;
                    }
                    if self.delta_fact(&[subject, predicate, member]) {
                        return true;
                    }
                }
            }
        }
        false
    }

    fn emit(&mut self, b: &[u64]) {
        let rule = self.rule;
        if let Mode::Frontier { .. } = &self.mode {
            if self.delta_since.is_some() && !self.replay_consumed_delta(b) {
                return;
            }
            let Mode::Frontier { sink } = &mut self.mode else {
                unreachable!()
            };
            match sink(b) {
                Ok(true) => {}
                Ok(false) => {
                    self.stop = true;
                }
                Err(e) => {
                    self.err.get_or_insert(e);
                    self.stop = true;
                    self.abort.store(true, Ordering::Relaxed);
                }
            }
            return;
        }
        if let Mode::Instances { head, target, .. } = &self.mode {
            if let Some(CHead::Triple(s, p, o)) = rule.head.get(*head) {
                let t = [self.val(*s, b), self.val(*p, b), self.val(*o, b)];
                if t == *target {
                    let Eval {
                        mode,
                        trail,
                        implicit,
                        stop,
                        ..
                    } = self;
                    if let Mode::Instances { sink, .. } = mode
                        && !sink(trail, implicit, b)
                    {
                        *stop = true;
                    }
                }
            }
            return;
        }
        // Full replay finds candidate bindings, not permission to fire old
        // instances again. In particular their fresh witnesses are not duplicate
        // concrete triples and cannot be filtered by the graph's set index.
        if matches!(self.mode, Mode::New)
            && self.delta_since.is_some()
            && !self.replay_consumed_delta(b)
        {
            return;
        }
        let existing = matches!(self.mode, Mode::Existing { .. });
        let to_sink = matches!(self.mode, Mode::NewSink { .. });
        if existing && !self.visited() {
            return;
        }
        for h in &rule.head {
            match h {
                CHead::Triple(s, p, o) => {
                    let mut t = [self.val(*s, b), self.val(*p, b), self.val(*o, b)];
                    let mut is_same_as_edge = false;
                    if !existing && let Some(eq) = self.g.equiv() {
                        if t[1] == eq.same_as_id() {
                            if eq.same_as(t[0], t[2]) {
                                let head_has_ne = rule.builtins.iter().any(|bi| {
                                    bi.kind == BuiltinKind::NotEqual
                                        && bi.args.len() == 2
                                        && ((bi.args[0] == *s && bi.args[1] == *o)
                                            || (bi.args[0] == *o && bi.args[1] == *s))
                                });
                                let distinct_consts =
                                    matches!((*s, *o), (Slot::Const(a), Slot::Const(b)) if a != b);
                                if head_has_ne || distinct_consts {
                                    continue;
                                }
                                if !matches!((*s, *o), (Slot::Const(_), Slot::Const(_))) {
                                    let r = eq.rep(t[0]);
                                    t = [r, t[1], r];
                                }
                                is_same_as_edge = true;
                            } else {
                                t = [eq.rep(t[0]), t[1], eq.rep(t[2])];
                                is_same_as_edge = true;
                            }
                        } else {
                            t = eq.canonical(t);
                        }
                    }
                    // many instances can have one head, which goes out once
                    if !existing && !to_sink && !is_same_as_edge && self.last_head == Some(t) {
                        continue;
                    }
                    let emit = if existing {
                        let held = match self.g.try_contains(&t) {
                            Ok(held) => held,
                            Err(e) => {
                                self.fail_read(e);
                                return;
                            }
                        };
                        held && match self.see(t) {
                            Some(new) => new,
                            None => return,
                        }
                    } else if is_same_as_edge {
                        if to_sink {
                            true
                        } else {
                            match self.see(t) {
                                Some(new) => new,
                                None => return,
                            }
                        }
                    } else if self.known_head(&t) {
                        if !to_sink {
                            self.last_head = Some(t);
                        }
                        false
                    } else if to_sink {
                        true
                    } else {
                        match self.see(t) {
                            Some(new) => {
                                self.last_head = Some(t);
                                new
                            }
                            None => return,
                        }
                    };
                    if emit {
                        if !self.push_out(t) {
                            return;
                        }
                        if let Some(mut buf) = self.capture.take() {
                            if let Err(e) =
                                crate::tier::records::capture(&mut buf, t, b, self.held())
                            {
                                self.fail(e);
                                return;
                            }
                            self.capture = Some(buf);
                        }
                    }
                }
                CHead::Action(action, args) => {
                    let vals: smallvec::SmallVec<[u64; 4]> =
                        args.iter().map(|a| self.val(*a, b)).collect();
                    crate::builtins::head_action(self, *action, &vals);
                }
            }
        }
    }
}

#[inline(always)]
fn unify(s: Slot, v: u64, b: &mut [u64], newly: &mut [usize; 3], n: &mut usize) -> bool {
    match s {
        Slot::Const(c) => c == v,
        Slot::Any => true,
        Slot::Var(x) => {
            if b[x] == 0 {
                b[x] = v;
                newly[*n] = x;
                *n += 1;
                true
            } else {
                b[x] == v
            }
        }
    }
}

// ================================================================= fixpoint ====

pub(crate) struct Limits {
    pub max_iterations: usize,
    pub max_inferred: usize,
    pub cancel: Option<Arc<AtomicBool>>,
    /// stop the run, as a cancel does, once this passes: a full run reads it with the
    /// cancel flag between iterations and inside its evaluations, and an evaluation it
    /// stops fails the run rather than ending an iteration early
    pub deadline: Option<std::time::Instant>,
    pub progress: Option<crate::ProgressFn>,
    /// the run's memory, against [`crate::ReasonOptions::max_memory`]
    pub budget: Arc<Budget>,
    /// evaluate transitive and equivalence rules with closure operators
    /// ([`crate::closure`]) when the program allows it
    pub closures: bool,
    /// the magic predicates of a demand program (spec F23 Phase 2): its operators close
    /// the adorned copies of transitive rules, each for the values its magic facts ask for
    pub magic: Option<Arc<rustc_hash::FxHashSet<u64>>>,
    /// order rule bodies from sampled bindings ([`sampled`]) where the sample makes an
    /// order clearly cheaper than the greedy one
    pub sampled_planning: bool,
    /// how `max_inferred` counts the facts of declared relations
    pub relations: RelationRows,
    /// how existential rules (TGDs) evaluate triggers
    pub chase_mode: crate::ChaseMode,
}

/// How a run's limit of inferred facts ([`Limits::max_inferred`]) counts the facts of
/// declared relations, which are internal rows that no output holds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum RelationRows {
    /// the limit counts triples, and the relation rows have their own bound
    /// ([`crate::graph::relation_row_bound`]): materialization's `--max-inferred`
    #[default]
    Bounded,
    /// the limit counts the relation rows with the triples: query-time reasoning's
    /// `maxDerived`, which caps every fact that is not a magic fact
    Counted,
    /// as [`Counted`](Self::Counted), and an iteration whose new facts would pass the
    /// limit fails before it merges them, so the graph never holds more than the limit:
    /// the relation rebuild of a cache candidate, within what the cache's limit leaves
    Exact,
}

impl Limits {
    /// The facts from id `lo` on that count against `max_inferred`.
    pub(crate) fn counted_since(&self, g: &Graph, lo: u32) -> usize {
        match self.relations {
            RelationRows::Bounded => g.inferred_since(lo),
            RelationRows::Counted | RelationRows::Exact => g.facts_since(lo),
        }
    }

    /// The bound of the relation rows from id `lo` on, when they have their own: `None`
    /// when the limit counts them, or the graph holds no declared relations.
    pub(crate) fn relation_row_bound(&self, g: &Graph) -> Option<usize> {
        (self.relations == RelationRows::Bounded && g.has_relations())
            .then(|| crate::graph::relation_row_bound(self.max_inferred))
    }

    /// Whether the run is cancelled or past its deadline.
    pub(crate) fn stopped(&self) -> bool {
        self.cancel
            .as_ref()
            .is_some_and(|c| c.load(Ordering::Relaxed))
            || self
                .deadline
                .is_some_and(|d| std::time::Instant::now() >= d)
    }

    /// The error of a run that [`stopped`](Self::stopped).
    pub(crate) fn stop_error(&self) -> anyhow::Error {
        if self
            .cancel
            .as_ref()
            .is_some_and(|c| c.load(Ordering::Relaxed))
        {
            anyhow::anyhow!("reasoning cancelled")
        } else {
            anyhow::anyhow!("reasoning passed its deadline")
        }
    }
}

#[derive(Debug)]
pub(crate) struct Outcome {
    pub iterations: usize,
    /// what the closure operators did
    pub closure: crate::closure::Stats,
}

/// In-memory rows per work item.
const CHUNK: usize = 2048;
/// Base-tier rows per work item.
const BASE_CHUNK: usize = 4096;

/// A share of an iteration's evaluation: rule `ri`'s plan from step `k`, with each of
/// the bindings `b` in turn (none bound when there are none), and the candidates of step
/// `k` restricted to `first`.
struct Item<'a> {
    ri: usize,
    steps: &'a [Step],
    k: usize,
    b: Vec<Vec<u64>>,
    first: Option<First<'a>>,
}

/// One parallel work unit of an iteration: either an ordinary `Eval` item or a slice of
/// a columnar 2-atom sorted-run join ([`crate::tier::join::BinaryJoinSpec`]).
enum WorkItem<'a> {
    Eval(Item<'a>),
    BinaryJoin {
        ri: usize,
        spec: Arc<crate::tier::join::BinaryJoinSpec>,
        slice: crate::tier::join::JoinSlice,
    },
    SpanningEq(equality_merge::EqWork),
}

impl WorkItem<'_> {
    #[inline]
    fn ri(&self) -> usize {
        match self {
            WorkItem::Eval(item) => item.ri,
            WorkItem::BinaryJoin { ri, .. } => *ri,
            WorkItem::SpanningEq(eq) => eq.ri,
        }
    }
}

/// The shares of the candidates of plan step `k` (an atom) with the bindings `b`: base
/// tier ranges, then in-memory row chunks. A step that is not an atom is one share.
fn shares<'g>(
    g: &'g Graph,
    r: &CRule,
    steps: &[Step],
    k: usize,
    b: &[u64],
) -> anyhow::Result<Vec<Option<First<'g>>>> {
    let Some(&Step::Atom { atom, lo, hi }) = steps.get(k) else {
        return Ok(vec![None]);
    };
    let a = &r.atoms[atom];
    let v = |s: Slot| match s {
        Slot::Const(c) => Some(c),
        Slot::Var(x) if b.get(x).copied().unwrap_or(0) != 0 => Some(b[x]),
        _ => None,
    };
    let (s, p, o) = (v(a.s), v(a.p), v(a.o));
    let mut out = Vec::new();
    if let Some(base) = g.base()
        && g.reads_base(lo, hi)
    {
        out.extend(
            base.ranges(s, p, o, BASE_CHUNK)?
                .into_iter()
                .map(|x| Some(First::Base(x))),
        );
    }
    let cands = g.cands(s, p, o, lo, hi);
    if !cands.is_empty() {
        out.extend(
            cands
                .chunks(CHUNK)
                .into_iter()
                .map(|c| Some(First::Rows(c))),
        );
    }
    Ok(out)
}

/// The in-memory candidates a backward search reads before a long base-tier lookup (see
/// [`Eval::rows_first`]).
const ROWS_FIRST: usize = 64;

/// Candidates per group of [`Eval::ahead`]: enough probes in flight to overlap their
/// cache misses, few enough that the group's rows are still in the first-level cache
/// when it is evaluated.
const AHEAD: usize = 16;

/// Tests turn [`Eval::probe_ahead`] off to compare its output with the evaluation one
/// candidate at a time.
#[cfg(test)]
pub(crate) static AHEAD_OFF: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// The groups [`Eval::ahead`] matched, for tests.
#[cfg(test)]
pub(crate) static AHEAD_GROUPS: AtomicUsize = AtomicUsize::new(0);

/// Bindings worked out up to plan step `d` before the work is split there.
const MAX_SPLIT_BINDINGS: usize = 1 << 16;

/// The fewest bindings a work item of a split evaluates in turn.
const MIN_BATCH: usize = 8;
/// Atom steps a split tries, from the second on, to find one that gives enough items.
const MAX_SPLIT_DEPTH: usize = 4;

/// The work of a plan split at step `d` (an atom): the bindings of the steps before it,
/// from the shares `first` of step 0, in the order a sequential evaluation visits them,
/// and the charge of the bindings. `None` when there are too many bindings.
///
/// A binding whose candidates at step `d` are many gets an item per share of them. The
/// others are evaluated in turn by items of [`MIN_BATCH`] or more consecutive bindings,
/// about `per_item` each, which read step `d` as any later step does: through the
/// remembered lookups and the blocks the item read last. Cutting each binding's
/// candidates into shares would cost a read of the index for each, and an evaluation of
/// its own for each share, which is most of the time of a small incremental run.
#[allow(clippy::too_many_arguments)]
fn split_at<'g>(
    g: &'g Graph,
    terms: &Terms,
    r: &CRule,
    steps: &'g [Step],
    ri: usize,
    d: usize,
    first: &[Option<First<'g>>],
    abort: &AtomicBool,
    limits: &Limits,
    items_wanted: usize,
    skip_sym: Option<&FxHashSet<u64>>,
) -> anyhow::Result<Option<(Vec<Item<'g>>, Held)>> {
    let per = r.nvars * 8 + 2 * size_of::<Vec<u64>>();
    type Part = anyhow::Result<Option<(Vec<Vec<u64>>, Held)>>;
    let run_part = |f: &Option<First<'g>>| -> Part {
        let mut ev = Eval::new(
            g,
            terms,
            r,
            steps,
            g.len(),
            abort,
            limits.cancel.as_deref(),
            usize::MAX,
            Mode::New,
            &limits.budget,
        );
        ev.set_deadline(limits.deadline);
        ev.swrl_cancel = limits.cancel.as_ref();
        ev.skip_sym = skip_sym;
        ev.collect_at = Some((d, MAX_SPLIT_BINDINGS));
        let mut b: smallvec::SmallVec<[u64; 16]> = smallvec::smallvec![0u64; r.nvars];
        ev.run(0, &mut b, f.clone());
        if let Some(e) = ev.err.take() {
            return Err(e);
        }
        let collected = std::mem::take(&mut ev.collected);
        // the bindings keep their charge
        let held = ev.held().split(collected.len() * per);
        Ok((collected.len() < MAX_SPLIT_BINDINGS).then_some((collected, held)))
    };
    let parts: Vec<Part> = if first.len() <= 1 {
        first.iter().map(run_part).collect()
    } else {
        first.par_iter().map(run_part).collect()
    };
    let mut held = Held::new(&limits.budget);
    let mut collected = Vec::with_capacity(parts.len());
    for p in parts {
        match p? {
            Some((v, h)) => {
                collected.push(v);
                held.absorb(h);
            }
            None => return Ok(None),
        }
    }
    let total: usize = collected.iter().map(Vec::len).sum();
    if total >= MAX_SPLIT_BINDINGS {
        return Ok(None);
    }
    // the slots of all bindings in one vector, alive until the loop below ends, while
    // the batches take the bindings over
    let slot = size_of::<Vec<u64>>();
    held.try_grow(total * slot)?;
    let mut bindings = Vec::with_capacity(total);
    for v in collected {
        bindings.extend(v);
    }
    let per_item = total.div_ceil(items_wanted.max(1)).max(MIN_BATCH);
    let mut items = Vec::new();
    let mut batch: Vec<Vec<u64>> = Vec::new();
    // a batch holds at most `per_item` bindings, and its slots are charged when it starts
    let push = |batch: &mut Vec<Vec<u64>>, held: &mut Held, b: Vec<u64>| {
        if batch.capacity() == 0 {
            held.try_grow(per_item * slot)?;
            batch.reserve_exact(per_item);
        }
        batch.push(b);
        Ok::<(), BudgetFailure>(())
    };
    let flush = |batch: &mut Vec<Vec<u64>>, items: &mut Vec<Item<'g>>, held: &mut Held| {
        if batch.is_empty() {
            return Ok::<(), BudgetFailure>(());
        }
        held.try_grow(size_of::<Item<'_>>())?;
        let b = seal_batch(std::mem::take(batch), held);
        items.push(Item {
            ri,
            steps,
            k: d,
            b,
            first: None,
        });
        Ok(())
    };
    let skip_var = steps.get(d).and_then(|step| match step {
        Step::Atom { atom, .. } => match r.atoms[*atom].p {
            Slot::Var(v) => Some(v),
            _ => None,
        },
        _ => None,
    });
    for b in bindings {
        if let (Some(skip), Some(pv)) = (skip_sym, skip_var)
            && skip.contains(&b[pv])
        {
            held.shrink(per);
            continue;
        }
        if !many_at(g, r, steps, d, &b) {
            push(&mut batch, &mut held, b)?;
            if batch.len() >= per_item {
                flush(&mut batch, &mut items, &mut held)?;
            }
            continue;
        }
        flush(&mut batch, &mut items, &mut held)?;
        for f in shares(g, r, steps, d, &b)? {
            held.try_grow(size_of::<Item<'_>>() + per)?;
            items.push(Item {
                ri,
                steps,
                k: d,
                b: vec![b.clone()],
                first: f,
            });
        }
    }
    flush(&mut batch, &mut items, &mut held)?;
    // the vector of all bindings has gone
    held.shrink(total * slot);
    Ok(Some((items, held)))
}

/// A batch of [`split_at`] as it becomes a work item. One cut short by a binding of many
/// candidates gives back the slots it reserved and did not fill, so that bindings of few
/// and many candidates in turn do not hold `per_item` slots for each binding.
fn seal_batch(mut b: Vec<Vec<u64>>, held: &mut Held) -> Vec<Vec<u64>> {
    let cap = b.capacity();
    if cap > b.len() {
        b.shrink_to_fit();
        held.shrink((cap - b.capacity()) * size_of::<Vec<u64>>());
    }
    b
}

/// Whether the candidates of plan step `k` (an atom) with the bindings `b` may be many:
/// the base tier's key range spans more than one block, or the in-memory rows are more
/// than a share of them.
fn many_at(g: &Graph, r: &CRule, steps: &[Step], k: usize, b: &[u64]) -> bool {
    let Some(&Step::Atom { atom, lo, hi }) = steps.get(k) else {
        return false;
    };
    let a = &r.atoms[atom];
    let v = |s: Slot| match s {
        Slot::Const(c) => Some(c),
        Slot::Var(x) if b.get(x).copied().unwrap_or(0) != 0 => Some(b[x]),
        _ => None,
    };
    let (s, p, o) = (v(a.s), v(a.p), v(a.o));
    if let Some(base) = g.base()
        && g.reads_base(lo, hi)
        && base.blocks(s, p, o) > 1
    {
        return true;
    }
    g.cands(s, p, o, lo, hi).len() > CHUNK
}

/// What a work item gave: its rule, its candidates with their charge, and its error.
type Done = (
    usize,
    Vec<Triple>,
    Held,
    Option<anyhow::Error>,
    crate::tier::records::Captured,
);

/// The rules of a program by the constant predicates of their atoms, so that a
/// semi-naive iteration plans only the rules an atom of which can read the iteration's
/// new facts. A rule with an atom of a variable predicate, or with a builtin that reads
/// facts outside its atoms, is planned in every iteration, as it is without the index.
pub(crate) struct RuleIndex {
    /// sorted, deduplicated rule indices grouped by constant predicate
    rules_by_pred: Vec<usize>,
    /// predicate id -> `(lo, hi)` slice in `rules_by_pred`
    pred_spans: FxHashMap<u64, (u32, u32)>,
    always: Vec<usize>,
    /// the atoms of every rule, which a full scan reads
    atoms: usize,
    /// the charge of `rules_by_pred`, `pred_spans` and `always`
    _held: Held,
}

impl RuleIndex {
    /// The index of `rules`, charged to `budget` before it is allocated. With `lists`, the
    /// ids of `rdf:first` and `rdf:rest`, a rule that reads lists is a candidate of the rows
    /// of both, as [`plan_iteration_with`] replays it for them.
    pub(crate) fn new_with(
        rules: &[CRule],
        budget: &Arc<Budget>,
        lists: Option<(u64, u64)>,
    ) -> Result<RuleIndex, BudgetFailure> {
        let replays = |r: &CRule| lists.is_some() && crate::ir::lower::reads_lists(r);
        let always_rule = |r: &CRule| {
            r.atoms.iter().any(|a| !matches!(a.p, Slot::Const(_)))
                || implicit_fact_reads(r).next().is_some()
        };
        let (mut n_always, mut n_pairs) = (0usize, 0usize);
        for r in rules {
            if always_rule(r) {
                n_always += 1;
            } else {
                n_pairs += r.atoms.len() + 2 * usize::from(replays(r));
            }
        }
        let pairs_bytes = n_pairs.saturating_mul(size_of::<(u64, usize)>());
        let always_bytes = n_always.saturating_mul(size_of::<usize>());
        let mut held = Held::try_new(budget, pairs_bytes.saturating_add(always_bytes))?;
        let mut pairs = Vec::with_capacity(n_pairs);
        let mut always = Vec::with_capacity(n_always);
        for (ri, r) in rules.iter().enumerate() {
            if always_rule(r) {
                always.push(ri);
                continue;
            }
            for a in &r.atoms {
                if let Slot::Const(p) = a.p {
                    pairs.push((p, ri));
                }
            }
            if let Some((first, rest)) = lists.filter(|_| replays(r)) {
                pairs.push((first, ri));
                pairs.push((rest, ri));
            }
        }
        pairs.sort_unstable();
        pairs.dedup();
        let mut n_preds = 0usize;
        let mut last_p: Option<u64> = None;
        for &(p, _) in &pairs {
            if last_p != Some(p) {
                n_preds += 1;
                last_p = Some(p);
            }
        }
        let span_entry = size_of::<(u64, (u32, u32))>();
        let est_map_bytes = if n_preds == 0 {
            0
        } else {
            table_bytes(table_grown(0, 0, n_preds), span_entry)
        };
        let flat_bytes = pairs.len().saturating_mul(size_of::<usize>());
        held.try_grow(flat_bytes.saturating_add(est_map_bytes))?;
        let mut rules_by_pred = Vec::with_capacity(pairs.len());
        let mut pred_spans: FxHashMap<u64, (u32, u32)> =
            FxHashMap::with_capacity_and_hasher(n_preds, Default::default());
        let mut i = 0usize;
        while i < pairs.len() {
            let p = pairs[i].0;
            let lo = rules_by_pred.len() as u32;
            while i < pairs.len() && pairs[i].0 == p {
                rules_by_pred.push(pairs[i].1);
                i += 1;
            }
            let hi = rules_by_pred.len() as u32;
            pred_spans.insert(p, (lo, hi));
        }
        drop(pairs);
        let actual_retained = always
            .capacity()
            .saturating_mul(size_of::<usize>())
            .saturating_add(rules_by_pred.capacity().saturating_mul(size_of::<usize>()))
            .saturating_add(table_bytes(pred_spans.capacity(), span_entry));
        if actual_retained > held.bytes() {
            held.try_grow(actual_retained - held.bytes())?;
        } else {
            held.shrink(held.bytes() - actual_retained);
        }
        let atoms = rules.iter().map(|r| r.atoms.len()).sum();
        Ok(RuleIndex {
            rules_by_pred,
            pred_spans,
            always,
            atoms,
            _held: held,
        })
    }

    /// The rules with an atom of predicate `p`.
    #[inline]
    fn rules_of(&self, p: u64) -> &[usize] {
        match self.pred_spans.get(&p) {
            Some(&(lo, hi)) => &self.rules_by_pred[lo as usize..hi as usize],
            None => &[],
        }
    }

    /// The rules, in order, that an iteration over the new rows from `ds` on may plan:
    /// those with an atom whose predicate one of the rows has, with the charge of the
    /// list. `None` when every rule is to be planned: when the rows include the base
    /// tier, whose predicates are not listed, or when the graph has more predicates than
    /// the program has atoms, so that a scan of the rules costs less than a scan of the
    /// predicates.
    pub(crate) fn candidates(
        &self,
        g: &Graph,
        ds: u32,
        budget: &Arc<Budget>,
    ) -> Result<Option<(Vec<usize>, Held)>, BudgetFailure> {
        if ds < g.offset() || g.predicate_count() > self.atoms {
            return Ok(None);
        }
        let mut n = self.always.len();
        let mut groups = usize::from(!self.always.is_empty());
        g.predicates_since(ds, |p| {
            let len = self.rules_of(p).len();
            if len > 0 {
                n += len;
                groups += 1;
            }
        });
        if n == 0 {
            return Ok(Some((Vec::new(), Held::new(budget))));
        }
        let held = Held::try_new(budget, n.saturating_mul(size_of::<usize>()))?;
        let mut out = Vec::with_capacity(n);
        out.extend_from_slice(&self.always);
        g.predicates_since(ds, |p| {
            let rs = self.rules_of(p);
            if !rs.is_empty() {
                out.extend_from_slice(rs);
            }
        });
        if groups > 1 {
            out.sort_unstable();
            out.dedup();
        }
        Ok(Some((out, held)))
    }
}

/// The plans of an iteration over the new rows `[ds, de)`: of every rule, or of the rules
/// `candidates` names, which must hold every rule that has a plan. With `lists`, the ids of `rdf:first` and `rdf:rest`, a rule
/// that reads lists is planned over every fact in an iteration whose delta holds list
/// cells, since a list cell can be the only new premise of its instance (item 839's plan,
/// Phase 2).
#[allow(clippy::too_many_arguments)]
pub(crate) fn plan_iteration_with(
    g: &Graph,
    rules: &[CRule],
    naive: bool,
    ds: u32,
    de: u32,
    candidates: Option<&[usize]>,
    limits: Option<&Limits>,
    lists: Option<(u64, u64)>,
) -> Vec<(usize, Vec<Step>)> {
    let mut tasks: Vec<(usize, Vec<Step>)> = Vec::new();
    let started = std::time::Instant::now();
    // the plans the sample changed, for the log
    let sampled = limits.is_some_and(|l| l.sampled_planning);
    let mut samples = sampled::Samples::new(g, limits);
    let mut changed = 0usize;
    let mut plan = |r: &CRule, ranges: &[(u32, u32)]| -> Option<Vec<Step>> {
        if sampled {
            let (steps, by_sample) =
                sampled::plan_cached(g, r, ranges, &mut samples, sampled::PROBES)?;
            changed += usize::from(by_sample);
            Some(steps)
        } else {
            plan(r, ranges, Some(g))
        }
    };
    // a join with an atom whose constant predicate has no rows in its range is empty
    let empty_skip = |r: &CRule, ranges: &[(u32, u32)], skip: Option<usize>, g: &Graph| {
        r.atoms
            .iter()
            .zip(ranges)
            .enumerate()
            .any(|(i, (a, &(lo, hi)))| {
                if skip == Some(i) {
                    return false;
                }
                match a.p {
                    Slot::Const(p) => g.count_p(p, lo, hi) == 0,
                    _ => lo >= hi,
                }
            })
    };
    let mut ranges: Vec<(u32, u32)> = Vec::new();
    let count = candidates.map_or(rules.len(), <[usize]>::len);
    for idx in 0..count {
        if limits.is_some_and(Limits::stopped) {
            break;
        }
        let ri = candidates.map_or(idx, |c| c[idx]);
        let r = &rules[ri];
        if naive {
            // naive evaluation over the base data (old = ∅)
            ranges.clear();
            ranges.resize(r.atoms.len(), (0, de));
            if empty_skip(r, &ranges, None, g) {
                continue;
            }
            if let Some(p) = plan(r, &ranges) {
                tasks.push((ri, p));
            }
            continue;
        }
        // An uncovered listForAll also reads positive facts outside the
        // atoms. A relevant implicit delta must reconsider the whole body;
        // one full plan covers its ordinary atom deltas as well.
        let implicit_delta = implicit_fact_delta(g, r, ds, de) || list_delta(g, r, ds, de, lists);
        if implicit_delta {
            ranges.clear();
            ranges.resize(r.atoms.len(), (0, de));
            if !empty_skip(r, &ranges, None, g)
                && let Some(p) = plan(r, &ranges)
            {
                tasks.push((ri, p));
            }
            continue;
        }
        // semi-naive: atom d reads the delta, atoms before it the old rows, atoms
        // after it everything
        for d in 0..r.atoms.len() {
            let a = &r.atoms[d];
            let has_delta = match a.p {
                Slot::Const(p) => g.count_p(p, ds, de) > 0,
                _ => de > ds,
            };
            if !has_delta {
                continue;
            }
            ranges.clear();
            for i in 0..r.atoms.len() {
                ranges.push(match i.cmp(&d) {
                    std::cmp::Ordering::Less => (0, ds),
                    std::cmp::Ordering::Equal => (ds, de),
                    std::cmp::Ordering::Greater => (0, de),
                });
            }
            if empty_skip(r, &ranges, Some(d), g) {
                continue;
            }
            if let Some(p) = plan(r, &ranges) {
                tasks.push((ri, p));
            }
        }
    }
    if sampled {
        tracing::debug!(
            plans = tasks.len(),
            changed,
            plan_us = started.elapsed().as_micros() as u64,
            "sampled rule plans"
        );
    }
    tasks
}

/// Run the rules to a fixpoint. Derived triples are appended to `g`.
///
/// With `start`, the rows before it are already closed under the rules and the rows from
/// it on are new: evaluation is semi-naive from the first iteration.
///
/// Every buffer and table the evaluation and the merges allocate is charged to
/// `limits.budget` before it grows. The first charge past the limit stops the
/// iteration's other work items at their next check and fails the run with the rule
/// that was being evaluated.
pub(crate) fn run(
    g: &mut Graph,
    rules: &[CRule],
    terms: &Terms,
    limits: &Limits,
    start: Option<u32>,
) -> anyhow::Result<Outcome> {
    run_observed(g, rules, terms, limits, start, None)
}

/// Evaluate a program of the IR to its fixpoint (item 839's plan, §1.3 and §10.2). A
/// program without an IR feature runs as Jena's rules do, in one stratum with Jena's
/// `noValue`. One with relations and no negation runs its lowered rules in one stratum.
/// One with an IR feature and a negation runs by strata, each stratum to its fixpoint
/// before the next, so its negated atoms and its `noValue`s read complete lower strata,
/// and a warning names each rule of Jena's form whose `noValue` is read that way. The
/// strata share the run's limits: the inferred facts and the iterations count across
/// them. In the lowered rules, a rule that reads lists is replayed when list cells
/// arrive, unless the program is [`ordered`](crate::ir::Program::ordered), as the OWL 2 RL
/// rules are, and keeps Jena's list order, in which the caller restarts the run when a
/// derived list fact appears.
pub(crate) fn run_program(
    g: &mut Graph,
    program: &crate::ir::Program,
    terms: &Terms,
    limits: &Limits,
    warnings: &mut crate::budget::WorkingWarnings,
) -> anyhow::Result<Outcome> {
    run_program_retained(g, program, terms, limits, warnings, false)
}

pub(crate) fn run_program_retained(
    g: &mut Graph,
    program: &crate::ir::Program,
    terms: &Terms,
    limits: &Limits,
    warnings: &mut crate::budget::WorkingWarnings,
    keep_records: bool,
) -> anyhow::Result<Outcome> {
    use crate::ir::lower::Shape;
    let lowered = program
        .lower(&limits.budget)
        .map_err(crate::ir::lower::LowerError::into_anyhow)?;
    if keep_records
        && !lowered.has_existentials()
        && lowered
            .strata
            .iter()
            .flatten()
            .all(|r| maintenance_blocker(r, terms, lowered.shape == Shape::Strata).is_none())
    {
        g.enable_records(lowered.strata.iter().flatten())?;
    }
    if !program.relations.is_empty() {
        g.set_relations();
    }
    for &ri in &lowered.stratified_novalue {
        match program.include(ri) {
            Some(set) => warnings.push_fmt(format_args!(
                "the noValue of rule '{}' of the included rule set <{set}> reads complete lower strata, since the program runs by strata",
                program.rules[ri].name
            ))?,
            None => warnings.push_fmt(format_args!(
                "the noValue of rule '{}' reads complete lower strata, since the program runs by strata",
                program.rules[ri].name
            ))?,
        }
    }
    // the built-in OWL relations keep the Jena path's order of list reads
    let lists = (!program.ordered).then_some((terms.rdf_first, terms.rdf_rest));
    if lowered.has_existentials() {
        let base_len = g.len();
        let mut iterations = 0;
        for s in 0..lowered.strata.len() {
            if limits.stopped() {
                return Err(limits.stop_error());
            }
            let datalog = &lowered.strata[s];
            let chase = &lowered.chase[s];
            if chase.is_empty() {
                if datalog.is_empty() {
                    continue;
                }
                let origin = Origin {
                    base_len: Some(base_len),
                    iterations,
                    lists,
                    same_as_compression: None,
                    compact_sym_trans: None,
                    record_base: 0,
                };
                iterations = run_from(g, datalog, terms, limits, None, None, origin)?.iterations;
            } else {
                iterations = chase::run_chase_stratum(
                    g, datalog, chase, terms, limits, base_len, iterations, lists,
                )?;
            }
        }
        return Ok(Outcome {
            iterations,
            closure: Default::default(),
        });
    }
    match lowered.shape {
        Shape::Jena => run(g, &lowered.strata[0], terms, limits, None),
        Shape::Monotone => run_from(
            g,
            &lowered.strata[0],
            terms,
            limits,
            None,
            None,
            Origin {
                lists,
                ..Origin::default()
            },
        ),
        Shape::Strata => {
            let base_len = g.len();
            let mut iterations = 0;
            let mut record_base = 0;
            for rules in &lowered.strata {
                if rules.is_empty() {
                    continue;
                }
                if limits.stopped() {
                    return Err(limits.stop_error());
                }
                let origin = Origin {
                    base_len: Some(base_len),
                    iterations,
                    lists,
                    same_as_compression: None,
                    compact_sym_trans: None,
                    record_base,
                };
                record_base += rules.len();
                iterations = run_from(g, rules, terms, limits, None, None, origin)?.iterations;
            }
            Ok(Outcome {
                iterations,
                closure: Default::default(),
            })
        }
    }
}

/// Observe immutable merge boundaries for the bounded positive proof plan.
/// With no observer this is exactly the ordinary evaluator.
pub(crate) fn run_observed(
    g: &mut Graph,
    rules: &[CRule],
    terms: &Terms,
    limits: &Limits,
    start: Option<u32>,
    boundary: Option<&mut dyn FnMut(u32)>,
) -> anyhow::Result<Outcome> {
    run_from(g, rules, terms, limits, start, boundary, Origin::default())
}

/// Explicit capability enabling compact symmetric+transitive equivalence components
/// for built-in OWL-RL runs, carrying predicates disabled by earlier fallback restarts.
#[derive(Clone, Copy)]
pub(crate) struct CompactSymTrans<'a> {
    pub disabled: &'a FxHashSet<u64>,
    pub prior_fallbacks: &'a [(u64, &'static str)],
}

/// Where a run of rules stands in a run of a program by strata (item 839's plan, §1.8):
/// the length of the graph before the program's first stratum, which the limit of
/// inferred facts counts from, and the iterations its lower strata took, which the limit
/// of iterations counts with. With `lists`, the ids of `rdf:first` and `rdf:rest`, rules
/// that read lists are replayed when list cells arrive ([`plan_iteration_with`]).
#[derive(Clone, Copy, Default)]
pub(crate) struct Origin<'a> {
    /// Index of the first rule of this stratum in the retained schema.
    pub record_base: usize,
    pub base_len: Option<u32>,
    pub iterations: usize,
    pub lists: Option<(u64, u64)>,
    /// Whether Union-Find `owl:sameAs` canonical compression is enabled.
    /// `None` leaves it disabled for direct low-level `engine::run` callers that read
    /// `Graph` without expanding `EquivTable` or catching `RestartSameAs`; high-level
    /// entry points (`derive_here`) pass `Some(...)` explicitly.
    pub same_as_compression: Option<bool>,
    /// Explicit capability enabling compact symmetric+transitive predicate components
    /// (only passed from `derive_here` for built-in OWL-RL with `closure_operators` on
    /// and no custom rules/extras/demand/witnesses).
    pub compact_sym_trans: Option<CompactSymTrans<'a>>,
}

/// Compact in first-occurrence order before mutating the graph. A successful
/// admission is also the insertion batch, so neither tier needs a second probe.
fn admit_facts(
    g: &Graph,
    results: &mut [(usize, Vec<Triple>)],
    left: usize,
    limits: &Limits,
    compact: bool,
) -> anyhow::Result<bool> {
    let mut held = Held::new(&limits.budget);
    let mut fresh = FxHashSet::default();
    let mut visits = 0usize;
    for (_, rows) in results {
        let mut kept = 0;
        for i in 0..rows.len() {
            if visits.is_multiple_of(256) && limits.stopped() {
                return Err(limits.stop_error());
            }
            visits += 1;
            let t = rows[i];
            if fresh.contains(&t) || g.try_contains(&t)? {
                continue;
            }
            if fresh.len() == left {
                return Ok(false);
            }
            crate::predicate_components::set_insert_charged(&mut fresh, t, &mut held)?;
            if compact {
                rows[kept] = t;
                kept += 1;
            }
        }
        if compact {
            rows.truncate(kept);
        }
    }
    Ok(true)
}

/// [`run_observed`] from `origin`.
pub(crate) fn run_from(
    g: &mut Graph,
    rules: &[CRule],
    terms: &Terms,
    limits: &Limits,
    start: Option<u32>,
    boundary: Option<&mut dyn FnMut(u32)>,
    origin: Origin<'_>,
) -> anyhow::Result<Outcome> {
    run_from_with_dirty(g, rules, terms, limits, start, boundary, origin, None)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn run_from_with_dirty(
    g: &mut Graph,
    rules: &[CRule],
    terms: &Terms,
    limits: &Limits,
    start: Option<u32>,
    mut boundary: Option<&mut dyn FnMut(u32)>,
    origin: Origin<'_>,
    mut dirty_preds: Option<(FxHashSet<u64>, Held)>,
) -> anyhow::Result<Outcome> {
    let here = g.len();
    let base_len = origin.base_len.unwrap_or(here).min(here);
    if let Some(note) = boundary.as_mut() {
        note(here);
    }
    let abort = AtomicBool::new(false);
    // the deadline among them, so an evaluation it stopped never ends an iteration
    let cancelled = || limits.stopped();
    if cancelled() {
        return Err(limits.stop_error());
    }
    let mut iteration = origin.iterations;
    let (mut ds, mut de) = (start.unwrap_or(0).min(here), here);
    // the run's first iteration, which is naive without a start
    let first_naive = |iteration: usize| iteration == origin.iterations && start.is_none();
    let memory = |e: BudgetFailure, iteration: usize| -> anyhow::Error {
        e.with_context(format!(" (in iteration {})", iteration + 1))
            .into()
    };
    let index =
        RuleIndex::new_with(rules, &limits.budget, origin.lists).map_err(|e| memory(e, 0))?;
    // an observer of merge boundaries needs every fact to follow from the facts before
    // its boundary in one rule step, which a closure does not
    let mut closures = if limits.closures && boundary.is_none() {
        crate::closure::Closures::detect(rules, terms, start, limits.magic.as_deref())?
    } else {
        None
    };
    let use_same_as = origin.same_as_compression.unwrap_or(false)
        && limits.closures
        && boundary.is_none()
        && start.is_none();
    let mut same_as_state = if use_same_as {
        setup_same_as_compression(g, rules, terms, limits)?
    } else {
        None
    };
    if let Some((plan, _)) = &same_as_state {
        if let Some(c) = closures.as_mut() {
            c.disable_replaced(&plan.replaced);
        }
        de = g.len();
    }
    let use_compact_sym_trans = origin.compact_sym_trans.is_some()
        && limits.closures
        && closures.is_some()
        && boundary.is_none()
        && start.is_none()
        && limits.magic.is_none();
    let mut compact_comps =
        if let (true, Some(cfg)) = (use_compact_sym_trans, origin.compact_sym_trans) {
            let comps = crate::predicate_components::PredicateComponents::setup(
                g,
                rules,
                terms,
                cfg.disabled,
                cfg.prior_fallbacks,
                &limits.budget,
                limits.cancel.as_deref(),
            )
            .map_err(|e| match BudgetFailure::from_anyhow(&e) {
                Some(m) => memory(m, 0),
                None => e,
            })?;
            de = g.len();
            Some(comps)
        } else {
            None
        };
    if let Some((dirty, dirty_held)) = dirty_preds.take() {
        if let Some(c) = closures.as_mut()
            && !dirty.is_empty()
        {
            c.reset_predicates(&dirty);
        }
        drop(dirty);
        drop(dirty_held);
    }
    let use_spanning_eq = limits.closures && boundary.is_none() && limits.magic.is_none();
    let spanning_eq = if use_spanning_eq {
        equality_merge::SpanningEqualityPlan::detect(
            rules,
            terms,
            same_as_state.is_some(),
            start.is_some(),
        )
        .map_err(|e| memory(e, 0))?
    } else {
        None
    };
    if let Some(c) = &closures {
        tracing::debug!(operators = ?c.describe(rules), "closure operators");
    }
    // rules the ordinary evaluator takes back from an operator, with one full evaluation
    let mut refresh: Vec<usize> = Vec::new();
    if let (Some(st), Some(sp)) = (start, &spanning_eq)
        && let Some(ri) = sp.incremental_key_agree_refresh(g, st)
    {
        refresh.push(ri);
    }
    loop {
        terms.analysis_round(iteration);
        // the facts from `ds` on are this iteration's delta: a compaction must not merge
        // their runs with older ones while the iteration reads them
        g.set_compaction_floor(ds);
        if cancelled() {
            return Err(limits.stop_error());
        }
        if iteration >= limits.max_iterations {
            anyhow::bail!(
                "reasoning did not reach a fixpoint within {} iterations ({} triples derived so far)",
                limits.max_iterations,
                g.len() - base_len
            );
        }
        limits.budget.check().map_err(|e| memory(e, iteration))?;
        if let Some(p) = &limits.progress {
            let f = 0.1 + 0.7 * (1.0 - 1.0 / (iteration as f32 + 1.0));
            p(
                f,
                &format!(
                    "iteration {} ({} derived)",
                    iteration + 1,
                    g.len() - base_len
                ),
            );
        }
        // ---- plans for this iteration
        let t_iter = std::time::Instant::now();
        let naive = first_naive(iteration);
        let candidates = if naive {
            None
        } else {
            index
                .candidates(g, ds, &limits.budget)
                .map_err(|e| memory(e, iteration))?
        };
        let mut tasks = match (&closures, &same_as_state, &spanning_eq) {
            (None, None, None) if refresh.is_empty() => plan_iteration_with(
                g,
                rules,
                naive,
                ds,
                de,
                candidates.as_ref().map(|(c, _)| c.as_slice()),
                Some(limits),
                origin.lists,
            ),
            _ => {
                let keep = |ri: &usize| {
                    !refresh.contains(ri)
                        && !closures.as_ref().is_some_and(|c| c.replaces(*ri))
                        && !same_as_state.as_ref().is_some_and(|(p, _)| p.replaces(*ri))
                        && !spanning_eq.as_ref().is_some_and(|s| s.replaces(*ri))
                };
                let list: Vec<usize> = match &candidates {
                    Some((c, _)) => c.iter().copied().filter(keep).collect(),
                    None => (0..rules.len()).filter(keep).collect(),
                };
                plan_iteration_with(
                    g,
                    rules,
                    naive,
                    ds,
                    de,
                    Some(&list),
                    Some(limits),
                    origin.lists,
                )
            }
        };
        if !refresh.is_empty() {
            tasks.extend(plan_iteration_with(
                g,
                rules,
                true,
                ds,
                de,
                Some(&refresh),
                Some(limits),
                origin.lists,
            ));
            refresh.clear();
        }
        if cancelled() {
            return Err(limits.stop_error());
        }
        let (mut ensured_s, mut ensured_o) = (false, false);
        for (ri, p) in &tasks {
            if ensured_s && ensured_o {
                break;
            }
            let (s, o) = index_needs(&rules[*ri], p);
            if s && !ensured_s {
                g.ensure_index(true, true)
                    .map_err(|e| memory(e, iteration))?;
                ensured_s = true;
            }
            if o && !ensured_o {
                g.ensure_index(false, true)
                    .map_err(|e| memory(e, iteration))?;
                ensured_o = true;
            }
        }
        #[cfg(feature = "plan-probe")]
        if planprobe::enabled() {
            // the orders the probe tries read the whole tier by subject and by object,
            // which the run is charged for and keeps
            g.ensure_index(true, true)
                .map_err(|e| memory(e, iteration))?;
            g.ensure_index(false, true)
                .map_err(|e| memory(e, iteration))?;
            planprobe::probe(
                g,
                rules,
                terms,
                &tasks,
                iteration,
                !first_naive(iteration),
                ds,
                de,
            );
        }
        // ---- split into parallel work items
        let gr: &Graph = g;
        let mut work: Vec<WorkItem<'_>> = Vec::new();
        // the charge of the split bindings, for the iteration
        let mut split_held = Held::new(&limits.budget);
        let split_min = rayon::current_num_threads().max(1) * 4;
        let columnar_joins = limits.closures && boundary.is_none();
        let list_head_skip = Some([terms.rdf_first, terms.rdf_rest]);
        let sym_skip = match closures.as_mut() {
            Some(c) => Some(
                c.refresh_sym_skip(de, compact_comps.as_ref(), &limits.budget)
                    .map_err(|e| memory(e, iteration))?,
            ),
            None => None,
        };
        for (ri, p) in &tasks {
            let r = &rules[*ri];
            let rule_sym_skip = sym_skip.and_then(|m| m.get(ri)).filter(|s| !s.is_empty());
            if columnar_joins
                && rule_sym_skip.is_none()
                && let Some(spec) =
                    crate::tier::join::BinaryJoinSpec::detect(gr, r, p, list_head_skip)
            {
                let (slices, slices_held) = spec
                    .slices(gr, &limits.budget, &cancelled)
                    .map_err(|e| memory(e, iteration))?;
                if cancelled() {
                    return Err(limits.stop_error());
                }
                if !slices.is_empty() {
                    let add = slices.len();
                    if work.len() + add > work.capacity() {
                        let old = work.capacity();
                        let next = (old * 2).max(work.len() + add).max(16);
                        split_held
                            .try_grow(next * size_of::<WorkItem<'_>>())
                            .map_err(|e| memory(e, iteration))?;
                        work.reserve_exact(next - work.len());
                        split_held.shrink(old * size_of::<WorkItem<'_>>());
                    }
                    let spec = Arc::new(spec);
                    work.extend(slices.into_iter().map(|slice| WorkItem::BinaryJoin {
                        ri: *ri,
                        spec: spec.clone(),
                        slice,
                    }));
                }
                // Release the temporary slice vector's charge as soon as its iterator is
                // consumed, rather than holding it across subsequent tasks.
                drop(slices_held);
                continue;
            }
            let first = shares(gr, r, p, 0, &[])?;
            // a first step with few candidates followed by a large join runs on one
            // thread: then the bindings up to the next atom are worked out first, and the
            // work is split on that atom's candidates
            let implicit_replay = !first_naive(iteration) && implicit_fact_delta(gr, r, ds, de);
            // Prefix bindings do not retain their consumed-delta bit. Replays
            // still shard first-atom candidates but traverse each binding whole.
            let deeper = (!implicit_replay && first.len() < split_min)
                .then(|| {
                    p.iter()
                        .skip(1)
                        .position(|s| matches!(s, Step::Atom { .. }))
                })
                .flatten()
                .map(|d| d + 1);
            if let Some(mut d) = deeper {
                // a step that binds few rows splits no better than the first, so the
                // split moves on to later atoms while it gives too few items
                let mut best = None;
                for _ in 0..MAX_SPLIT_DEPTH {
                    let split = split_at(
                        gr,
                        terms,
                        r,
                        p,
                        *ri,
                        d,
                        &first,
                        &abort,
                        limits,
                        split_min,
                        rule_sym_skip,
                    )
                    .map_err(|e| match BudgetFailure::from_anyhow(&e) {
                        Some(m) => memory(m, iteration),
                        None => e,
                    })?;
                    let Some((items, held)) = split else {
                        break;
                    };
                    let enough = items.len() >= split_min;
                    best = Some((items, held));
                    let next = p
                        .iter()
                        .skip(d + 1)
                        .position(|s| matches!(s, Step::Atom { .. }));
                    match next {
                        Some(n) if !enough => d += 1 + n,
                        _ => break,
                    }
                }
                if let Some((items, held)) = best {
                    work.extend(items.into_iter().map(WorkItem::Eval));
                    split_held.absorb(held);
                    continue;
                }
            }
            work.extend(first.into_iter().map(|f| {
                WorkItem::Eval(Item {
                    ri: *ri,
                    steps: p.as_slice(),
                    k: 0,
                    b: Vec::new(),
                    first: f,
                })
            }));
        }
        if let Some(sp) = &spanning_eq {
            let (eq_items, eq_held) = sp
                .plan_iteration(gr, terms, naive, ds, de, limits)
                .map_err(|e| match BudgetFailure::from_anyhow(&e) {
                    Some(m) => memory(m, iteration),
                    None => e,
                })?;
            split_held.absorb(eq_held);
            if !eq_items.is_empty() {
                let add = eq_items.len();
                if work.len() + add > work.capacity() {
                    let old = work.capacity();
                    let next = (old * 2).max(work.len() + add).max(16);
                    split_held
                        .try_grow(next * size_of::<WorkItem<'_>>())
                        .map_err(|e| memory(e, iteration))?;
                    work.reserve_exact(next - work.len());
                    split_held.shrink(old * size_of::<WorkItem<'_>>());
                }
                work.extend(eq_items.into_iter().map(WorkItem::SpanningEq));
            }
        }
        let produced = AtomicUsize::new(0);
        let budget = limits
            .max_inferred
            .saturating_sub(limits.counted_since(gr, base_len));
        // the relation rows the run may still add under their own bound: none when the
        // limit counts them or the graph holds no declared relations, so a program of
        // triples alone keeps its ceiling of candidates
        let relation_budget = limits
            .relation_row_bound(gr)
            .map_or(0, |b| b.saturating_sub(gr.relation_rows(base_len)));
        // the candidates an evaluation may produce for the limit of inferred facts, with
        // room for the magic facts of a demand program and the relation rows with their
        // own bound, which the limit does not count; memory is checked by the charges as
        // the candidates arrive
        let max_out = budget
            .saturating_add(gr.hidden_rows(0))
            .saturating_add(relation_budget)
            .saturating_mul(4)
            .saturating_add(1 << 20);
        let timed = tracing::enabled!(tracing::Level::TRACE);
        let item_time: Vec<AtomicUsize> = if timed {
            rules.iter().map(|_| AtomicUsize::new(0)).collect()
        } else {
            Vec::new()
        };
        let item_stats: Vec<[AtomicUsize; 4]> = if timed {
            rules
                .iter()
                .map(|_| std::array::from_fn(|_| AtomicUsize::new(0)))
                .collect()
        } else {
            Vec::new()
        };
        let t_eval = std::time::Instant::now();
        let eval_work = |work_item: &WorkItem<'_>| -> Done {
            let ri = work_item.ri();
            // an item that starts after another failed or the run was cancelled
            // does nothing
            if abort.load(Ordering::Relaxed) || cancelled() {
                return (ri, Vec::new(), Held::new(&limits.budget), None, None);
            }
            let t_item = timed.then(std::time::Instant::now);
            match work_item {
                WorkItem::SpanningEq(eq_work) => {
                    let (out, held, err) = eq_work.execute(
                        gr,
                        terms,
                        &rules[ri].name,
                        &abort,
                        limits.cancel.as_deref(),
                        limits.deadline,
                        max_out,
                        &limits.budget,
                    );
                    let total = produced.fetch_add(out.len(), Ordering::Relaxed) + out.len();
                    if total > max_out || err.is_some() {
                        abort.store(true, Ordering::Relaxed);
                    }
                    if let Some(t) = t_item {
                        item_time[ri]
                            .fetch_add(t.elapsed().as_micros() as usize, Ordering::Relaxed);
                    }
                    (ri, out, held, err, None)
                }
                WorkItem::BinaryJoin { spec, slice, .. } => {
                    let (out, held, err, captured) = spec.execute_slice(
                        gr,
                        terms,
                        *slice,
                        &abort,
                        limits.cancel.as_deref(),
                        limits.deadline,
                        max_out,
                        &limits.budget,
                    );
                    let total = produced.fetch_add(out.len(), Ordering::Relaxed) + out.len();
                    if total > max_out || err.is_some() {
                        abort.store(true, Ordering::Relaxed);
                    }
                    if let Some(t) = t_item {
                        item_time[ri]
                            .fetch_add(t.elapsed().as_micros() as usize, Ordering::Relaxed);
                    }
                    (ri, out, held, err, captured)
                }
                WorkItem::Eval(item) => {
                    let r = &rules[ri];
                    let mut ev = Eval::new(
                        gr,
                        terms,
                        r,
                        item.steps,
                        de,
                        &abort,
                        limits.cancel.as_deref(),
                        max_out,
                        Mode::New,
                        &limits.budget,
                    );
                    if gr.tier().records.is_some() && crate::tier::records::recordable(r) {
                        ev.capture = Some(Vec::new());
                    }
                    ev.set_deadline(limits.deadline);
                    ev.swrl_cancel = limits.cancel.as_ref();
                    ev.skip_sym = sym_skip.and_then(|m| m.get(&ri)).filter(|s| !s.is_empty());
                    // Facts are immutable until the merge, so this is the same
                    // replay classification used for planning and work splitting.
                    // a replay for list cells fires every instance it finds, since a list
                    // cell it reads may be the instance's only new premise and the
                    // consumed-delta filter does not see list cells
                    if !first_naive(iteration)
                        && implicit_fact_delta(gr, r, ds, de)
                        && !list_delta(gr, r, ds, de, origin.lists)
                    {
                        ev.delta_since = Some(ds);
                    }
                    // Wide rules spill the per-worker binding beyond the inline slots.
                    let _binding = if r.nvars > 16 {
                        let bytes = r
                            .nvars
                            .checked_mul(size_of::<u64>())
                            .ok_or_else(|| limits.budget.overflow());
                        match bytes.and_then(|n| Held::try_new(&limits.budget, n)) {
                            Ok(held) => Some(held),
                            Err(e) => {
                                abort.store(true, Ordering::Relaxed);
                                return (
                                    ri,
                                    Vec::new(),
                                    Held::new(&limits.budget),
                                    Some(e.into()),
                                    None,
                                );
                            }
                        }
                    } else {
                        None
                    };
                    let mut buf: smallvec::SmallVec<[u64; 16]> = smallvec::smallvec![0u64; r.nvars];
                    if item.b.is_empty() {
                        ev.run(item.k, &mut buf, item.first.clone());
                    }
                    for b in &item.b {
                        if ev.err.is_some() || abort.load(Ordering::Relaxed) {
                            break;
                        }
                        buf.copy_from_slice(b);
                        ev.run(item.k, &mut buf, item.first.clone());
                    }
                    let total = produced.fetch_add(ev.out.len(), Ordering::Relaxed) + ev.out.len();
                    if total > max_out || ev.err.is_some() {
                        abort.store(true, Ordering::Relaxed);
                    }
                    if let Some(t) = t_item {
                        item_time[ri]
                            .fetch_add(t.elapsed().as_micros() as usize, Ordering::Relaxed);
                        for (s, v) in item_stats[ri].iter().zip(ev.stats) {
                            s.fetch_add(v as usize, Ordering::Relaxed);
                        }
                    }
                    let (out, held) = ev.take_out();
                    let captured = ev.capture.take().filter(|v| !v.is_empty()).map(|buf| {
                        let h = ev.held().split(buf.capacity() * 8);
                        (buf, h)
                    });
                    (ri, out, held, ev.err.take(), captured)
                }
            }
        };
        let results: Vec<Done> = if work.is_empty() {
            Vec::new()
        } else if work.len() == 1 {
            vec![eval_work(&work[0])]
        } else {
            work.par_iter().map(eval_work).collect()
        };
        drop(split_held);
        if timed {
            // the threads' busy time against the wall time of the evaluation: the rest is
            // the wait at the iteration's barrier, and scheduling
            let busy: usize = item_time.iter().map(|t| t.load(Ordering::Relaxed)).sum();
            let wall = t_eval.elapsed().as_micros() as usize;
            tracing::trace!(
                iteration,
                busy_ms = busy / 1000,
                wall_ms = wall / 1000,
                threads = rayon::current_num_threads(),
                "evaluation busy time"
            );
            let mut by_rule: Vec<(usize, usize)> = item_time
                .iter()
                .enumerate()
                .map(|(i, t)| (t.load(Ordering::Relaxed), i))
                .filter(|x| x.0 > 0)
                .collect();
            by_rule.sort_unstable_by(|a, b| b.cmp(a));
            for (us, ri) in by_rule.into_iter().take(8) {
                let items = work.iter().filter(|w| w.ri() == ri).count();
                let [rows, facts, known, delta] =
                    item_stats[ri].each_ref().map(|a| a.load(Ordering::Relaxed));
                tracing::trace!(
                    iteration,
                    rule = %rules[ri].name,
                    ms = us / 1000,
                    items,
                    rows,
                    facts,
                    known,
                    delta,
                    "rule time"
                );
            }
        }
        // Preserve each worker's diagnostic. Only memory errors need the
        // iteration number added here.
        let mut outs_held = Held::new(&limits.budget);
        let mut instances = Vec::new();
        let mut instance_held = Held::new(&limits.budget);
        let mut results: Vec<(usize, Vec<Triple>)> = {
            let mut ok = Vec::with_capacity(results.len());
            for (ri, out, held, err, captured) in results {
                if let Some(e) = err {
                    return Err(match BudgetFailure::from_anyhow(&e) {
                        Some(m) => memory(m, iteration),
                        None => e,
                    });
                }
                outs_held.absorb(held);
                if let Some((buf, h)) = captured {
                    instance_held.absorb(h);
                    push_charged(&mut instances, &mut instance_held, (ri, buf))?;
                }
                ok.push((ri, out));
            }
            ok
        };
        let top_rule = |results: &[(usize, Vec<Triple>)]| {
            let mut per: FxHashMap<usize, usize> = FxHashMap::default();
            for (ri, out) in results {
                *per.entry(*ri).or_default() += out.len();
            }
            per.into_iter()
                .max_by_key(|x| (x.1, std::cmp::Reverse(x.0)))
                .map_or(String::new(), |(ri, n)| {
                    format!(
                        " (rule '{}' produced {n} candidate triples in iteration {})",
                        rules[ri].name,
                        iteration + 1
                    )
                })
        };
        if cancelled() {
            return Err(limits.stop_error());
        }
        let candidates = produced.load(Ordering::Relaxed);
        if candidates > max_out {
            tracing::debug!(candidates, max_out, "candidates past the limit");
            return Err(crate::InferredLimitExceeded {
                limit: limits.max_inferred,
                context: top_rule(&results),
            }
            .into());
        }
        let overflow = if limits.counted_since(g, base_len) + candidates > limits.max_inferred {
            top_rule(&results)
        } else {
            String::new()
        };
        // a run that must not hold more facts than its limit counts the new facts among
        // the candidates before it merges and indexes them
        let append_admitted = limits.relations == RelationRows::Exact
            && same_as_state.is_none()
            && compact_comps.is_none();
        if limits.relations == RelationRows::Exact {
            let left = limits
                .max_inferred
                .saturating_sub(limits.counted_since(g, base_len));
            if !admit_facts(g, &mut results, left, limits, append_admitted).map_err(|e| {
                match BudgetFailure::from_anyhow(&e) {
                    Some(m) => memory(m, iteration),
                    None => e,
                }
            })? {
                return Err(crate::InferredLimitExceeded {
                    limit: limits.max_inferred,
                    context: format!(
                        " (iteration {} would derive more than the {left} facts left){overflow}",
                        iteration + 1
                    ),
                }
                .into());
            }
        }
        // ---- merge: the work items borrow the graph, and the merge changes it
        drop(work);
        let eval_ms = t_iter.elapsed().as_millis() as u64;
        let t_merge = std::time::Instant::now();
        let before = g.len();
        let (same_as_batch, same_as_held) = if let Some((plan, guard)) = &same_as_state {
            extract_same_as_events(&mut results, plan, guard, limits).map_err(|e| {
                match BudgetFailure::from_anyhow(&e) {
                    Some(m) => memory(m.with_context(overflow.clone()), iteration),
                    None => e,
                }
            })?
        } else {
            (SameAsBatch::default(), Held::new(&limits.budget))
        };
        let (comp_batch, comp_held) = if let Some(comps) = &compact_comps {
            comps
                .extract_head_events(
                    &mut results,
                    g,
                    terms,
                    &limits.budget,
                    limits.cancel.as_deref(),
                )
                .map_err(|e| match BudgetFailure::from_anyhow(&e) {
                    Some(m) => memory(m.with_context(overflow.clone()), iteration),
                    None => e,
                })?
        } else {
            (
                crate::predicate_components::ComponentBatch::default(),
                Held::new(&limits.budget),
            )
        };
        let outs = results.into_iter().map(|(_, out)| out);
        // Compression extracts events by rule identity. Its canonicalization
        // can change the keys after admission, so keep the regular merge there.
        if append_admitted {
            g.append_admitted(outs, outs_held, cancelled, || limits.stop_error())
        } else {
            g.merge_controlled(outs.collect(), outs_held, &cancelled, || {
                limits.stop_error()
            })
            .map(|_| ())
        }
        .map_err(|e| match BudgetFailure::from_anyhow(&e) {
            Some(m) => memory(m.with_context(overflow.clone()), iteration),
            None => e,
        })?;
        // The evaluator reads the previous frontier. The first candidate
        // for a new id therefore supplies a well-founded proof, even when
        // a later work item independently produced the same head.
        for (ri, buf) in instances {
            for (i, instance) in buf.chunks_exact(3 + rules[ri].nvars).enumerate() {
                if i.is_multiple_of(1024) && cancelled() {
                    return Err(limits.stop_error());
                }
                let t = [instance[0], instance[1], instance[2]];
                if let Some(row) = g.position(&t)
                    && row >= before
                {
                    g.record_instance(row, origin.record_base + ri, &instance[3..])?;
                }
            }
        }
        drop(instance_held);
        if let Some(comps) = &compact_comps {
            comps.check_same_as_edges(&same_as_batch.edges)?;
        }
        let mut same_as_refresh: Vec<usize> = Vec::new();
        if let Some((plan, _)) = &mut same_as_state {
            apply_same_as_edges(
                g,
                plan,
                &same_as_batch,
                terms,
                limits,
                iteration,
                before,
                &mut same_as_refresh,
            )
            .map_err(|e| match BudgetFailure::from_anyhow(&e) {
                Some(m) => memory(m.with_context(overflow.clone()), iteration),
                None => e,
            })?;
        }
        drop(same_as_batch);
        drop(same_as_held);
        if let Some(comps) = compact_comps.as_mut() {
            comps
                .ingest_validate_and_discover(
                    g,
                    &comp_batch,
                    terms,
                    &limits.budget,
                    limits.cancel.as_deref(),
                )
                .map_err(|e| match BudgetFailure::from_anyhow(&e) {
                    Some(m) => memory(m.with_context(overflow.clone()), iteration),
                    None => e,
                })?;
        }
        drop(comp_batch);
        drop(comp_held);
        if let Some(note) = boundary.as_mut() {
            note(g.len());
        }
        let mut new = g.len() - before;
        if let Some(c) = closures.as_mut() {
            let t_close = std::time::Instant::now();
            let closed = g.len();
            if let Some(comps) = compact_comps.take() {
                g.set_components(Some(comps));
            }
            let stepped_res = c.step(
                g,
                terms,
                &limits.budget,
                limits.cancel.as_deref(),
                (max_out, limits.max_inferred),
                rules,
            );
            compact_comps = g.take_components();
            let stepped = stepped_res.map_err(|e| match BudgetFailure::from_anyhow(&e) {
                Some(m) => memory(m, iteration),
                None => e,
            })?;
            new += stepped.added as u32;
            refresh = stepped.refresh;
            tracing::debug!(
                iteration = iteration + 1,
                new = g.len() - closed,
                close_ms = t_close.elapsed().as_millis() as u64,
                used_bytes = limits.budget.used(),
                peak_bytes = limits.budget.peak(),
                tier_bytes = g.heap_bytes(),
                "closure operators"
            );
        }
        if let Some(comps) = compact_comps.as_mut() {
            comps
                .validate_and_discover_rows(g, terms, &limits.budget, limits.cancel.as_deref())
                .map_err(|e| match BudgetFailure::from_anyhow(&e) {
                    Some(m) => memory(m.with_context(overflow.clone()), iteration),
                    None => e,
                })?;
            let comp_added = comps
                .step_rules(g, terms, &limits.budget, limits.cancel.as_deref())
                .map_err(|e| match BudgetFailure::from_anyhow(&e) {
                    Some(m) => memory(m.with_context(overflow.clone()), iteration),
                    None => e,
                })?;
            new += comp_added;
        }
        if !same_as_refresh.is_empty() {
            for ri in same_as_refresh {
                if !refresh.contains(&ri) && !spanning_eq.as_ref().is_some_and(|s| s.replaces(ri)) {
                    refresh.push(ri);
                }
            }
        }
        iteration += 1;
        let (index_cap, index_len, index_cap_max, index_cap_min) = g.index_shape();
        tracing::debug!(
            iteration,
            new,
            visible = g.inferred_since(base_len),
            candidates,
            eval_ms,
            merge_ms = t_merge.elapsed().as_millis() as u64,
            used_bytes = limits.budget.used(),
            peak_bytes = limits.budget.peak(),
            tier_bytes = g.heap_bytes(),
            index_cap,
            index_len,
            index_cap_max,
            index_cap_min,
            "reasoner iteration"
        );
        if limits.counted_since(g, base_len) > limits.max_inferred {
            return Err(crate::InferredLimitExceeded {
                limit: limits.max_inferred,
                context: overflow,
            }
            .into());
        }
        if let Some(relation_bound) = limits.relation_row_bound(g) {
            let relation_rows = g.relation_rows(base_len);
            if relation_rows > relation_bound {
                return Err(crate::InferredLimitExceeded {
                    limit: limits.max_inferred,
                    context: format!(
                        " (the rules derived {relation_rows} relation rows, past their bound of {relation_bound}, four for each inferred triple of the limit){overflow}"
                    ),
                }
                .into());
            }
        }
        limits
            .budget
            .check()
            .map_err(|e| memory(e.with_context(overflow.clone()), iteration - 1))?;
        if new == 0
            && refresh.is_empty()
            && !compact_comps
                .as_ref()
                .is_some_and(crate::predicate_components::PredicateComponents::has_pending_work)
        {
            break;
        }
        ds = de;
        de = g.len();
    }
    if cancelled() {
        return Err(limits.stop_error());
    }
    g.set_compaction_floor(u32::MAX);
    if let Some(eq) = g.equiv_mut() {
        eq.sort_all_classes();
    }
    if let Some(comps) = compact_comps {
        comps.verify_final_eligibility(g, terms, limits.cancel.as_deref())?;
        g.set_components(Some(comps));
    }
    tracing::debug!(
        derived = g.len() - base_len,
        tier_bytes = g.heap_bytes(),
        peak_bytes = limits.budget.peak(),
        rss_peak_kib = proc_status("VmHWM"),
        "derived tier"
    );
    Ok(Outcome {
        iterations: iteration,
        closure: closures.map(|c| c.stats()).unwrap_or_default(),
    })
}

#[derive(Default)]
struct SameAsBatch {
    edges: Vec<[u64; 2]>,
    exact_selfs: Vec<u64>,
    class_selfs: Vec<u64>,
}

fn push_charged<T>(v: &mut Vec<T>, held: &mut Held, val: T) -> Result<(), BudgetFailure> {
    if v.len() == v.capacity() {
        let old = v.capacity();
        let next = (old * 2).max(16);
        held.try_grow(next * size_of::<T>())?;
        v.reserve_exact(next - v.len());
        held.shrink(old * size_of::<T>());
    }
    v.push(val);
    Ok(())
}

/// Detect and initialize Union-Find `owl:sameAs` canonical compression for a full run.
/// Returns `Ok(None)` if the rule set or initial data does not admit compression.
fn setup_same_as_compression(
    g: &mut Graph,
    rules: &[CRule],
    terms: &Terms,
    limits: &Limits,
) -> anyhow::Result<Option<(crate::equiv::SameAsPlan, crate::equiv::SameAsSchemaGuard)>> {
    if limits.stopped() {
        return Err(limits.stop_error());
    }
    let Some((plan, guard)) =
        crate::equiv::SameAsPlan::detect(rules, terms, limits.magic.as_deref())?
    else {
        return Ok(None);
    };
    if let Some(base) = g.base() {
        let custom = guard.base_has_custom(base, &mut || {
            if limits.stopped() {
                Err(limits.stop_error())
            } else {
                Ok(())
            }
        })?;
        if custom {
            return Ok(None);
        }
    }
    let mut equiv = crate::equiv::EquivTable::new(
        plan.same_as,
        plan.irreflexive,
        plan.pinned.clone(),
        &limits.budget,
    )?;
    // Absorb initial `owl:sameAs` edges and diagonal self-pairs from the base tier and
    // any preloaded derived rows.
    let mut abort_setup = false;
    let mut saw_any_same_as = false;
    if let Some(base) = g.base_arc() {
        let mut err: Option<anyhow::Error> = None;
        let mut ticks = 0usize;
        base.for_each(None, Some(plan.same_as), None, |t| {
            ticks += 1;
            if ticks & 0x3FF == 0 && limits.stopped() {
                err = Some(limits.stop_error());
                return false;
            }
            saw_any_same_as = true;
            if t[0] == t[2] {
                if let Err(e) = equiv.record_base_self(t[0]) {
                    err = Some(e.into());
                    return false;
                }
                return true;
            }
            if crate::equiv::unsafe_merge_reason(t[0], t[2], plan.same_as, terms, plan.list_ids)
                .is_some()
            {
                abort_setup = true;
                return false;
            }
            match equiv.union(t[0], t[2]) {
                Ok(crate::equiv::UnionOutcome::PinnedConflict) => {
                    abort_setup = true;
                    false
                }
                Ok(_) => true,
                Err(e) => {
                    err = Some(e.into());
                    false
                }
            }
        })?;
        if let Some(e) = err {
            return Err(e);
        }
    }
    if limits.stopped() {
        return Err(limits.stop_error());
    }
    if abort_setup {
        return Ok(None);
    }
    if g.live() > 0 {
        let mut initial_same: Vec<[u64; 2]> = Vec::new();
        let mut initial_held = Held::new(&limits.budget);
        let mut ticks = 0usize;
        for t in g.live_facts() {
            ticks += 1;
            if ticks & 0x3FF == 0 && limits.stopped() {
                return Err(limits.stop_error());
            }
            if t[1] == plan.same_as {
                saw_any_same_as = true;
                if t[0] == t[2] {
                    equiv.record_derived_self_exact(t[0])?;
                } else {
                    push_charged(&mut initial_same, &mut initial_held, [t[0], t[2]])?;
                }
            }
        }
        for [x, y] in initial_same {
            ticks += 1;
            if ticks & 0x3FF == 0 && limits.stopped() {
                return Err(limits.stop_error());
            }
            if crate::equiv::unsafe_merge_reason(x, y, plan.same_as, terms, plan.list_ids).is_some()
            {
                return Ok(None);
            }
            if matches!(
                equiv.union(x, y)?,
                crate::equiv::UnionOutcome::PinnedConflict
            ) {
                return Ok(None);
            }
        }
        drop(initial_held);
    }
    let (demoted, demoted_held) = equiv.try_non_rep_members(&limits.budget)?;
    g.set_equiv(Some(equiv));
    if !demoted.is_empty() {
        let (rewritten, held) =
            g.recanonicalize_demoted(&demoted, plan.list_ids, &|| limits.stopped())?;
        if !rewritten.is_empty() {
            g.merge(vec![rewritten], held)?;
        }
    }
    drop(demoted);
    drop(demoted_held);
    if saw_any_same_as
        && let Some(rdf1_t) = plan.rdf1_triple
        && !g.try_contains(&rdf1_t)?
    {
        let h = Held::try_new(&limits.budget, size_of::<Triple>())?;
        g.merge(vec![vec![rdf1_t]], h)?;
    }
    if limits.stopped() {
        return Err(limits.stop_error());
    }
    Ok(Some((plan, guard)))
}

/// Separate newly derived `owl:sameAs` merge edges and diagonal self-pairs from regular
/// canonical triples in `results`, charging the extracted buffers to the run budget, and
/// verify that no derived triple attaches a custom schema axiom to `owl:sameAs`.
fn extract_same_as_events(
    results: &mut [(usize, Vec<Triple>)],
    plan: &crate::equiv::SameAsPlan,
    guard: &crate::equiv::SameAsSchemaGuard,
    limits: &Limits,
) -> anyhow::Result<(SameAsBatch, Held)> {
    let mut batch = SameAsBatch::default();
    let mut held = Held::new(&limits.budget);
    let same_as = plan.same_as;
    let mut ticks = 0usize;
    for (ri, out) in results.iter_mut() {
        let self_mode = plan.self_mode(*ri);
        let mut write = 0;
        for read in 0..out.len() {
            ticks += 1;
            if ticks & 0x3FF == 0 && limits.stopped() {
                return Err(limits.stop_error());
            }
            let t = out[read];
            if t[1] == same_as {
                if t[0] != t[2] {
                    push_charged(&mut batch.edges, &mut held, [t[0], t[2]])?;
                } else {
                    match self_mode {
                        crate::equiv::SameAsSelfMode::None => {}
                        crate::equiv::SameAsSelfMode::Exact => {
                            push_charged(&mut batch.exact_selfs, &mut held, t[0])?;
                        }
                        crate::equiv::SameAsSelfMode::Class => {
                            push_charged(&mut batch.class_selfs, &mut held, t[0])?;
                        }
                    }
                }
                continue;
            }
            if (t[0] == same_as || t[2] == same_as) && guard.is_custom(&t) {
                return Err(crate::equiv::RestartSameAs::new(
                    "derived custom schema axiom on owl:sameAs",
                )
                .into());
            }
            out[write] = t;
            write += 1;
        }
        out.truncate(write);
    }
    Ok((batch, held))
}

/// Absorb `batch` into `g`'s Union-Find table, re-canonicalize any newly demoted
/// representatives, evaluate intercepted unary equivalence rules (`eq-class`/`eq-prop`),
/// and queue `plural_sensitive` / `member_sensitive` rules for refresh.
#[allow(clippy::too_many_arguments)]
fn apply_same_as_edges(
    g: &mut Graph,
    plan: &crate::equiv::SameAsPlan,
    batch: &SameAsBatch,
    terms: &Terms,
    limits: &Limits,
    iteration: usize,
    before: u32,
    refresh: &mut Vec<usize>,
) -> anyhow::Result<()> {
    if limits.stopped() {
        return Err(limits.stop_error());
    }
    let mut newly_demoted: Vec<u64> = Vec::new();
    let mut newly_plural: Vec<u64> = Vec::new();
    let mut scratch_held = Held::new(&limits.budget);
    let mut ticks = 0usize;
    let saw_any_same_as =
        !batch.edges.is_empty() || !batch.exact_selfs.is_empty() || !batch.class_selfs.is_empty();
    if saw_any_same_as {
        let eq = g.equiv_mut().expect("same_as compression active");
        for &[x, y] in &batch.edges {
            ticks += 1;
            if ticks & 0x3FF == 0 && limits.stopped() {
                return Err(limits.stop_error());
            }
            if x == y {
                continue;
            }
            if let Some(reason) =
                crate::equiv::unsafe_merge_reason(x, y, plan.same_as, terms, plan.list_ids)
            {
                return Err(crate::equiv::RestartSameAs::new(reason).into());
            }
            match eq.union(x, y)? {
                crate::equiv::UnionOutcome::Unchanged => {}
                crate::equiv::UnionOutcome::PinnedConflict => {
                    return Err(crate::equiv::RestartSameAs::new(
                        "two distinct rule constants merged by owl:sameAs",
                    )
                    .into());
                }
                crate::equiv::UnionOutcome::Merged {
                    demoted,
                    kept,
                    kept_was_singleton,
                } => {
                    push_charged(&mut newly_demoted, &mut scratch_held, demoted)?;
                    if kept_was_singleton {
                        push_charged(&mut newly_plural, &mut scratch_held, kept)?;
                    }
                }
            }
        }
        for &x in &batch.exact_selfs {
            ticks += 1;
            if ticks & 0x3FF == 0 && limits.stopped() {
                return Err(limits.stop_error());
            }
            eq.record_derived_self_exact(x)?;
        }
        for &x in &batch.class_selfs {
            ticks += 1;
            if ticks & 0x3FF == 0 && limits.stopped() {
                return Err(limits.stop_error());
            }
            eq.record_derived_self_class(x)?;
        }
    }
    if !newly_demoted.is_empty() {
        let (rewritten, held) =
            g.recanonicalize_demoted(&newly_demoted, plan.list_ids, &|| limits.stopped())?;
        if !rewritten.is_empty() {
            g.merge(vec![rewritten], held)?;
        }
        // a relation fact whose tail holds a demoted term is rewritten too (item 517):
        // a rule that binds a tail column joins it with the canonical facts
        if g.has_relations() {
            let mut demoted: FxHashSet<u64> = FxHashSet::default();
            scratch_held.try_grow(table_bytes(newly_demoted.len(), size_of::<u64>()))?;
            demoted.extend(newly_demoted.iter().copied());
            let eq = g.equiv().expect("same_as compression active");
            let (moved, _moved_held) = terms.canonical_tails(&demoted, &|x| eq.rep(x))?;
            let (rewritten, held) = g.recanonicalize_tails(&moved, &|| limits.stopped())?;
            if !rewritten.is_empty() {
                g.merge(vec![rewritten], held)?;
            }
        }
    }
    if saw_any_same_as
        && let Some(rdf1_t) = plan.rdf1_triple
        && !g.try_contains(&rdf1_t)?
    {
        let h = Held::try_new(&limits.budget, size_of::<Triple>())?;
        g.merge(vec![vec![rdf1_t]], h)?;
    }
    // Evaluate unary equivalence rules (eq-class, eq-prop) directly over plural class roots.
    if !plan.unary_eq.is_empty() && g.equiv().is_some_and(|e| e.class_count() > 0) {
        let now = g.len();
        let mut memo = Memo::default();
        let mut derived: Vec<Triple> = Vec::new();
        let mut derived_held = Held::new(&limits.budget);
        let (roots, _roots_held) = g
            .equiv()
            .expect("active")
            .try_sorted_roots(&limits.budget)?;
        for u in &plan.unary_eq {
            let need =
                iteration == 0 || !newly_plural.is_empty() || g.count_p(u.guard_p, before, now) > 0;
            if !need {
                continue;
            }
            for &r in &roots {
                ticks += 1;
                if ticks & 0x3FF == 0 && limits.stopped() {
                    return Err(limits.stop_error());
                }
                if g.try_holds_before(&mut memo, &[r, u.guard_p, u.guard_o], now)?
                    && !g.try_holds_before(&mut memo, &[r, u.head_p, r], now)?
                {
                    push_charged(&mut derived, &mut derived_held, [r, u.head_p, r])?;
                }
            }
        }
        if !derived.is_empty() {
            g.merge(vec![derived], derived_held)?;
        }
    }
    if !newly_plural.is_empty() {
        refresh.extend(plan.plural_sensitive.iter().copied());
    }
    if !newly_demoted.is_empty() && !plan.member_sensitive.is_empty() {
        refresh.extend(plan.member_sensitive.iter().copied());
    }
    drop(newly_demoted);
    drop(newly_plural);
    drop(scratch_held);
    if limits.stopped() {
        return Err(limits.stop_error());
    }
    Ok(())
}
// ============================================================== incremental ====

/// Why a rule keeps a materialization from being maintained incrementally, if it does.
///
/// Incremental maintenance needs rules whose instances depend on the facts their atoms
/// match and on nothing else that can change: `noValue` is negation, `now` gives another
/// value in each run, `makeTemp` / `makeSkolem` and blank node constants create fresh
/// blank nodes in each run, a negated atom of item 839 is negation, head actions derive
/// facts from lists their body never matches, and a `listForAll` reads facts that no atom of the rule matches unless a
/// `listMember` and an atom over the same list cover them (as in `cls-int1`).
pub(crate) fn incremental_blocker(r: &CRule, terms: &Terms) -> Option<String> {
    maintenance_blocker(r, terms, false)
}

pub(crate) fn maintenance_blocker(r: &CRule, terms: &Terms, stratified: bool) -> Option<String> {
    fn local_bnode(x: &Slot, terms: &Terms) -> bool {
        match x {
            Slot::Const(c) => {
                sparkles_core::id::Id(*c).tag() == sparkles_core::id::Tag::Local
                    && terms.kind(*c) == crate::terms::Kind::BNode
            }
            _ => false,
        }
    }
    use crate::builtins::BuiltinKind as B;
    for b in &r.builtins {
        let why = match b.kind {
            B::NoValue | B::RelAbsent if stratified => continue,
            B::NoValue => "noValue is not monotonic",
            B::Now => "now gives a new value in each run",
            B::MakeTemp | B::MakeSkolem => "it creates blank nodes",
            B::RelAbsent => "a negated atom is not monotonic",
            // the columns of a relation head of arity 3 or more
            B::RelTuple if b.args[2..].iter().any(|s| local_bnode(s, terms)) => {
                "a blank node in the head is a new blank node in each run"
            }
            B::ListForAll if !list_for_all_covered(r, b) => {
                "its listForAll reads facts that no atom of the rule matches"
            }
            _ => continue,
        };
        return Some(format!("rule '{}': {why}", r.name));
    }
    for h in &r.head {
        match h {
            CHead::Action(..) => {
                return Some(format!(
                    "rule '{}': head actions derive facts from lists",
                    r.name
                ));
            }
            CHead::Triple(s, p, o) => {
                let bnode = [s, p, o].into_iter().any(|x| local_bnode(x, terms));
                if bnode {
                    return Some(format!(
                        "rule '{}': a blank node in the head is a new blank node in each run",
                        r.name
                    ));
                }
            }
        }
    }
    None
}

/// Positive facts a builtin reads outside the rule's explicit atoms.
pub(crate) fn builtin_fact_read(kind: crate::builtins::BuiltinKind, args: &[Slot]) -> Option<Atom> {
    (kind == crate::builtins::BuiltinKind::ListForAll).then(|| Atom {
        s: args[1],
        p: args[2],
        o: Slot::Any,
    })
}

/// Covered listForAll facts already have an explicit atom delta. Other positive
/// fact reads need their own scheduling and completeness dependencies.
fn implicit_fact_builtins(r: &CRule) -> impl Iterator<Item = (&CBuiltin, Atom)> + '_ {
    r.builtins.iter().filter_map(|b| {
        if list_for_all_covered(r, b) {
            None
        } else {
            builtin_fact_read(b.kind, &b.args).map(|read| (b, read))
        }
    })
}

pub(crate) fn implicit_fact_reads(r: &CRule) -> impl Iterator<Item = Atom> + '_ {
    implicit_fact_builtins(r).map(|(_, read)| read)
}

/// Whether rule `r` reads lists and the facts `[start, end)` hold list cells, when the run
/// replays list reads (`lists` holds `rdf:first` and `rdf:rest`).
fn list_delta(g: &Graph, r: &CRule, start: u32, end: u32, lists: Option<(u64, u64)>) -> bool {
    lists.is_some_and(|(first, rest)| {
        crate::ir::lower::reads_lists(r)
            && (g.count_p(first, start, end) > 0 || g.count_p(rest, start, end) > 0)
    })
}

fn implicit_fact_delta(g: &Graph, r: &CRule, start: u32, end: u32) -> bool {
    implicit_fact_reads(r).any(|a| match a.p {
        Slot::Const(p) => g.count_p(p, start, end) > 0,
        _ => end > start,
    })
}

/// `listForAll(?l, ?y, P)` is covered when the rule also has `listMember(?l, ?m)` and
/// the atom `(?y P ?m)`: every fact it reads is then matched by that atom in some
/// instance.
pub(crate) fn list_for_all_covered(r: &CRule, b: &CBuiltin) -> bool {
    if b.kind != crate::builtins::BuiltinKind::ListForAll {
        return false;
    }
    let &[l @ Slot::Var(_), y, p] = &b.args[..] else {
        return false;
    };
    r.builtins.iter().any(|m| {
        m.kind == crate::builtins::BuiltinKind::ListMember
            && m.args[0] == l
            && matches!(m.args[1], Slot::Var(_))
            && r.atoms
                .iter()
                .any(|a| a.s == y && a.p == p && a.o == m.args[1])
    })
}

/// Whether a rule reads RDF lists through builtins.
pub(crate) fn reads_lists(r: &CRule) -> bool {
    use crate::builtins::BuiltinKind as B;
    r.builtins.iter().any(|b| {
        matches!(
            b.kind,
            B::ListMember
                | B::ListContains
                | B::ListNotContains
                | B::ListLength
                | B::ListEntry
                | B::ListForAll
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn swrl_peer_abort_does_not_replace_the_initiating_error() {
        let graph = Graph::default();
        let terms =
            Terms::new(sparkles_core::store::Store::in_memory(Default::default()).snapshot());
        let budget = Budget::unlimited();
        let rule = CRule {
            name: "swrl".into(),
            atoms: vec![],
            builtins: vec![],
            head: vec![],
            nvars: 0,
        };
        for peer_stopped in [false, true] {
            let abort = AtomicBool::new(peer_stopped);
            let cancel = AtomicBool::new(!peer_stopped);
            let mut ev = Eval::new(
                &graph,
                &terms,
                &rule,
                &[],
                0,
                &abort,
                Some(&cancel),
                usize::MAX,
                Mode::New,
                &budget,
            );
            let error = ev.check_builtin().unwrap_err();
            ev.fail_builtin(error);
            assert!(ev.stop && abort.load(Ordering::Relaxed));
            if peer_stopped {
                assert!(ev.err.is_none());
            } else {
                assert_eq!(ev.err.take().unwrap().to_string(), "reasoning cancelled");
            }
        }
    }

    /// Batches cut short in turn by bindings of many candidates hold only their own
    /// slots and charge: a thousand singleton batches of a reservation of 250 slots
    /// keep the charge of a thousand slots.
    #[test]
    fn short_batches_give_back_their_spare_slots() {
        let budget = Budget::unlimited();
        let mut held = Held::new(&budget);
        let slot = size_of::<Vec<u64>>();
        let mut kept = Vec::new();
        for i in 0..1_000u64 {
            held.try_grow(250 * slot).unwrap();
            let mut b: Vec<Vec<u64>> = Vec::with_capacity(250);
            b.push(vec![i]);
            let b = seal_batch(b, &mut held);
            assert_eq!(b.capacity(), 1);
            kept.push(b);
        }
        assert_eq!(held.bytes(), 1_000 * slot);
    }

    /// The planner reads the distinct keys of the facts, not of the runs that hold them:
    /// the same facts merged in one batch or in two plan the same join and give a list
    /// link the same value. With per-run estimates, two runs of `P` counted 94 of its 100
    /// subjects and the plan started at `Q`, which finds the other value first.
    #[test]
    fn statistics_follow_the_facts_not_the_runs() {
        use sparkles_core::store::{Store, StoreOptions};
        let t = Terms::new(Store::in_memory(StoreOptions::default()).snapshot());
        let (p, q) = (1000, 1001);
        let atom = |s, p, o| Atom { s, p, o };
        for threads in [1, 4] {
            let pool = rayon::ThreadPoolBuilder::new()
                .num_threads(threads)
                .build()
                .unwrap();
            pool.install(|| {
                let mut got = Vec::new();
                for split in [false, true] {
                    let mut g = Graph::default();
                    let ps: Vec<Triple> = (1..=100)
                        .flat_map(|s| [[s, p, 10_000 + s * 10], [s, p, 10_001 + s * 10]])
                        .collect();
                    if split {
                        g.add_batch(ps[..100].iter().copied());
                        g.add_batch(ps[100..].iter().copied());
                    } else {
                        g.add_batch(ps);
                    }
                    g.add_batch(
                        [[1, q, 10_011], [1, q, 10_010]]
                            .into_iter()
                            .chain(
                                (2..=100).flat_map(|s| {
                                    [[s, q, 10_000 + s * 10], [s, q, 10_001 + s * 10]]
                                }),
                            )
                            .chain((2..=10).map(|s| [s, q, 999_999])),
                    );
                    g.add_batch([[999, t.rdf_rest, t.rdf_nil]]);
                    let r = CRule {
                        name: "list".into(),
                        nvars: 1,
                        builtins: vec![],
                        atoms: vec![
                            atom(Slot::Const(1), Slot::Const(p), Slot::Var(0)),
                            atom(Slot::Const(1), Slot::Const(q), Slot::Var(0)),
                        ],
                        head: vec![CHead::Triple(
                            Slot::Const(999),
                            Slot::Const(t.rdf_first),
                            Slot::Var(0),
                        )],
                    };
                    assert_eq!(g.pstats(p), (100, 200), "split {split}");
                    let lim = Limits {
                        max_iterations: 10,
                        max_inferred: 10_000,
                        cancel: None,
                        deadline: None,
                        progress: None,
                        budget: Budget::unlimited(),
                        closures: false,
                        magic: None,
                        sampled_planning: false,
                        relations: crate::engine::RelationRows::Bounded,
                        chase_mode: crate::ChaseMode::Restricted,
                    };
                    run(&mut g, &[r], &t, &lim, None).unwrap();
                    let list = g
                        .list(
                            &mut Memo::default(),
                            999,
                            t.rdf_first,
                            t.rdf_rest,
                            t.rdf_nil,
                            g.len(),
                        )
                        .unwrap()
                        .unwrap();
                    got.push(list[0]);
                }
                assert_eq!(got[0], got[1], "{threads} threads");
            });
        }
    }

    #[test]
    fn ahead_and_last_head_match_plain_closure_and_are_deterministic() {
        use sparkles_core::store::{Store, StoreOptions};
        let t = Terms::new(Store::in_memory(StoreOptions::default()).snapshot());
        let (p_edge, p_reach, p_type, p_dom, p_prop, c_node) = (1000, 1001, 1002, 1003, 1004, 2000);
        let atom = |s, p, o| Atom { s, p, o };
        let rules = vec![
            // 1-atom copy rule (leaf ahead fast path)
            CRule {
                name: "base_reach".into(),
                nvars: 2,
                builtins: vec![],
                atoms: vec![atom(Slot::Var(0), Slot::Const(p_edge), Slot::Var(1))],
                head: vec![CHead::Triple(
                    Slot::Var(0),
                    Slot::Const(p_reach),
                    Slot::Var(1),
                )],
            },
            // 2-atom transitive join (leaf ahead + semi-naive delta probes)
            CRule {
                name: "trans_reach".into(),
                nvars: 3,
                builtins: vec![],
                atoms: vec![
                    atom(Slot::Var(0), Slot::Const(p_reach), Slot::Var(1)),
                    atom(Slot::Var(1), Slot::Const(p_edge), Slot::Var(2)),
                ],
                head: vec![CHead::Triple(
                    Slot::Var(0),
                    Slot::Const(p_reach),
                    Slot::Var(2),
                )],
            },
            // Repeated-head fan-out (triggers plain fallback + last_head dedup)
            CRule {
                name: "dom_type".into(),
                nvars: 2,
                builtins: vec![],
                atoms: vec![atom(Slot::Var(0), Slot::Const(p_reach), Slot::Var(1))],
                head: vec![CHead::Triple(
                    Slot::Var(0),
                    Slot::Const(p_type),
                    Slot::Const(c_node),
                )],
            },
            // Constant head repeated for every fact (tests consecutive head dedup)
            CRule {
                name: "pred_prop".into(),
                nvars: 2,
                builtins: vec![],
                atoms: vec![atom(Slot::Var(0), Slot::Const(p_edge), Slot::Var(1))],
                head: vec![CHead::Triple(
                    Slot::Const(p_edge),
                    Slot::Const(p_dom),
                    Slot::Const(p_prop),
                )],
            },
            // Trailing check builtin (exercises non-leaf ahead path)
            CRule {
                name: "neq_reach".into(),
                nvars: 2,
                builtins: vec![CBuiltin {
                    origin: 0,
                    kind: BuiltinKind::NotEqual,
                    args: vec![Slot::Var(0), Slot::Var(1)],
                    inputs: vec![0, 1],
                    outputs: vec![],
                    regex: None,
                }],
                atoms: vec![atom(Slot::Var(0), Slot::Const(p_reach), Slot::Var(1))],
                head: vec![CHead::Triple(
                    Slot::Var(0),
                    Slot::Const(p_prop),
                    Slot::Var(1),
                )],
            },
        ];

        let seed_graph = |kill_extra: bool| {
            let mut g = Graph::default();
            let mut facts: Vec<Triple> = Vec::new();
            // Chain of 25 nodes plus a cycle and self-loop
            for i in 1..25u64 {
                facts.push([i, p_edge, i + 1]);
            }
            facts.push([25, p_edge, 20]);
            facts.push([1, p_edge, 1]);
            if kill_extra {
                facts.push([999, p_edge, 998]);
            }
            g.add_batch(facts);
            if kill_extra {
                g.kill(&[999, p_edge, 998]).unwrap();
            }
            g
        };

        // Reference closure using Mode::NewSink (bypasses probe_ahead and last_head)
        let mut ref_g = seed_graph(false);
        let abort = AtomicBool::new(false);
        let budget = Budget::unlimited();
        loop {
            let end = ref_g.len();
            let mut round_new: Vec<Triple> = Vec::new();
            let mut seen: FxHashSet<Triple> = FxHashSet::default();
            for r in &rules {
                let ranges = vec![(0, end); r.atoms.len()];
                let steps = plan(r, &ranges, Some(&ref_g)).unwrap();
                let mut sink = |tr: Triple| -> anyhow::Result<()> {
                    if seen.insert(tr) {
                        round_new.push(tr);
                    }
                    Ok(())
                };
                let mut ev = Eval::new(
                    &ref_g,
                    &t,
                    r,
                    &steps,
                    end,
                    &abort,
                    None,
                    usize::MAX,
                    Mode::NewSink { sink: &mut sink },
                    &budget,
                );
                ev.run(0, &mut vec![0u64; r.nvars], None);
                assert!(ev.err.is_none());
            }
            if round_new.is_empty() {
                break;
            }
            ref_g.add_batch(round_new);
        }
        let mut expected: Vec<Triple> = ref_g.live_facts().collect();
        expected.sort_unstable();

        // Compare against engine::run across 1 and 4 threads, with and without dead rows
        let mut first_order: Option<Vec<Triple>> = None;
        for kill_extra in [false, true] {
            for threads in [1, 4] {
                let pool = rayon::ThreadPoolBuilder::new()
                    .num_threads(threads)
                    .build()
                    .unwrap();
                pool.install(|| {
                    let mut g = seed_graph(kill_extra);
                    let lim = Limits {
                        max_iterations: 64,
                        max_inferred: 100_000,
                        cancel: None,
                        deadline: None,
                        progress: None,
                        budget: Budget::unlimited(),
                        closures: false,
                        magic: None,
                        sampled_planning: false,
                        relations: crate::engine::RelationRows::Bounded,
                        chase_mode: crate::ChaseMode::Restricted,
                    };
                    if threads == 4 {
                        g.enable_records(rules.iter()).unwrap();
                    }
                    run(&mut g, &rules, &t, &lim, None).unwrap();
                    if threads == 4 {
                        for i in 1..25 {
                            let (schema, values) = g.record(&[i, p_reach, i + 1]).unwrap();
                            assert_eq!(schema.name.as_ref(), "base_reach");
                            assert_eq!(values, [i, i + 1]);
                        }
                    }
                    let in_order: Vec<Triple> = g.live_facts().collect();
                    let mut sorted = in_order.clone();
                    sorted.sort_unstable();
                    assert_eq!(
                        sorted, expected,
                        "closure mismatch (threads={threads}, kill_extra={kill_extra})"
                    );
                    if !kill_extra {
                        if let Some(prev) = &first_order {
                            assert_eq!(prev, &in_order, "non-deterministic order");
                        } else {
                            first_order = Some(in_order);
                        }
                    }
                });
            }
        }
    }

    #[test]
    fn semi_naive_cancellation_stops_promptly() {
        use sparkles_core::store::{Store, StoreOptions};
        let t = Terms::new(Store::in_memory(StoreOptions::default()).snapshot());
        let (p, q) = (1000, 1001);
        let mut g = Graph::default();
        // 50 x 50 = 2,500 join matches (exceeds 1,024-tick abort poll cadence)
        g.add_batch((1..=50u64).map(|i| [i, p, i]));
        let rule = CRule {
            name: "cart".into(),
            nvars: 2,
            builtins: vec![],
            atoms: vec![
                Atom {
                    s: Slot::Var(0),
                    p: Slot::Const(p),
                    o: Slot::Var(0),
                },
                Atom {
                    s: Slot::Var(1),
                    p: Slot::Const(p),
                    o: Slot::Var(1),
                },
            ],
            head: vec![CHead::Triple(Slot::Var(0), Slot::Const(q), Slot::Var(1))],
        };
        let cancel = Arc::new(AtomicBool::new(true));
        let lim = Limits {
            max_iterations: 10,
            max_inferred: 100_000,
            cancel: Some(cancel.clone()),
            deadline: None,
            progress: None,
            budget: Budget::unlimited(),
            closures: false,
            magic: None,
            sampled_planning: false,
            relations: crate::engine::RelationRows::Bounded,
            chase_mode: crate::ChaseMode::Restricted,
        };
        let err = run(&mut g, std::slice::from_ref(&rule), &t, &lim, None)
            .expect_err("cancelled run must fail");
        assert!(
            err.to_string().contains("cancelled"),
            "unexpected error: {err:#}"
        );

        // Also test mid-evaluation cancellation directly in Eval's leaf ahead path
        let ranges = vec![(0, g.len()); 2];
        let steps = plan(&rule, &ranges, Some(&g)).unwrap();
        let abort = AtomicBool::new(false);
        let budget = Budget::unlimited();
        let mut ev = Eval::new(
            &g,
            &t,
            &rule,
            &steps,
            g.len(),
            &abort,
            Some(&cancel),
            usize::MAX,
            Mode::New,
            &budget,
        );
        ev.run(0, &mut [0u64; 2], None);
        assert!(ev.stopped(), "Eval must stop when cancel is set");
        assert!(
            ev.out.len() < 2500,
            "Eval should stop before emitting all 2500 triples, emitted {}",
            ev.out.len()
        );
    }

    #[test]
    fn tight_memory_budget_refuses_and_releases_cleanly() {
        use sparkles_core::store::{Store, StoreOptions};
        let t = Terms::new(Store::in_memory(StoreOptions::default()).snapshot());
        let (p, q) = (1000, 1001);
        let mut g = Graph::default();
        // 100 x 100 = 10,000 derived triples (> 240 KiB of out + seen tables)
        g.add_batch((1..=100u64).map(|i| [i, p, i]));
        let rule = CRule {
            name: "cart".into(),
            nvars: 2,
            builtins: vec![],
            atoms: vec![
                Atom {
                    s: Slot::Var(0),
                    p: Slot::Const(p),
                    o: Slot::Var(0),
                },
                Atom {
                    s: Slot::Var(1),
                    p: Slot::Const(p),
                    o: Slot::Var(1),
                },
            ],
            head: vec![CHead::Triple(Slot::Var(0), Slot::Const(q), Slot::Var(1))],
        };
        let tight = Budget::new(Some(32 * 1024));
        let lim = Limits {
            max_iterations: 10,
            max_inferred: 100_000,
            cancel: None,
            deadline: None,
            progress: None,
            budget: tight.clone(),
            closures: false,
            magic: None,
            sampled_planning: false,
            relations: crate::engine::RelationRows::Bounded,
            chase_mode: crate::ChaseMode::Restricted,
        };
        let err = run(&mut g, &[rule], &t, &lim, None)
            .expect_err("32 KiB budget must refuse 10,000 derived triples");
        assert!(
            BudgetFailure::from_anyhow(&err).is_some(),
            "expected BudgetFailure, got {err:#}"
        );
        drop(g);
        drop(lim);
        assert_eq!(tight.used(), 0, "all budget charges must be released");
    }
}

#[cfg(test)]
mod index_tests {
    use super::*;

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    fn slot(r: &mut Rng, nvars: usize, preds: bool) -> Slot {
        match r.below(6) {
            0 if preds => Slot::Any,
            0..=2 => Slot::Var(r.below(nvars as u64) as usize),
            _ if preds => Slot::Const(100 + r.below(12)),
            _ => Slot::Const(1 + r.below(8)),
        }
    }

    fn rule(r: &mut Rng) -> CRule {
        let nvars = 1 + r.below(4) as usize;
        let atoms = (0..r.below(4))
            .map(|_| Atom {
                s: slot(r, nvars, false),
                p: if r.below(5) == 0 {
                    slot(r, nvars, true)
                } else {
                    Slot::Const(100 + r.below(12))
                },
                o: slot(r, nvars, false),
            })
            .collect();
        CRule {
            name: "random".into(),
            nvars,
            atoms,
            builtins: Vec::new(),
            head: vec![CHead::Triple(
                Slot::Var(0),
                Slot::Const(100 + r.below(12)),
                Slot::Var(0),
            )],
        }
    }

    /// For random programs, graphs and new-row ranges, an iteration plans the same tasks
    /// over the rules the index names as over every rule.
    #[test]
    fn indexed_planning_equals_planning_every_rule() {
        let (mut planned, mut skipped) = (0, 0);
        for seed in 1..=300u64 {
            let mut r = Rng(seed * 7_919 + 1);
            let rules: Vec<CRule> = (0..1 + r.below(40)).map(|_| rule(&mut r)).collect();
            let budget = Budget::unlimited();
            let index = RuleIndex::new_with(&rules, &budget, None).unwrap();
            let mut g = Graph::default();
            let n = r.below(200);
            g.add_batch((0..n).map(|_| [1 + r.below(8), 100 + r.below(12), 1 + r.below(8)]));
            let len = g.len();
            let ds = r.below(len as u64 + 1) as u32;
            let de = ds + r.below((len - ds) as u64 + 1) as u32;
            for naive in [false, true] {
                let candidates = if naive {
                    None
                } else {
                    index.candidates(&g, ds, &budget).unwrap()
                };
                let indexed = plan_iteration_with(
                    &g,
                    &rules,
                    naive,
                    ds,
                    de,
                    candidates.as_ref().map(|(c, _)| c.as_slice()),
                    None,
                    None,
                );
                let every = plan_iteration_with(&g, &rules, naive, ds, de, None, None, None);
                planned += every.len();
                skipped += candidates
                    .as_ref()
                    .map_or(0, |(c, _)| rules.len() - c.len());
                assert_eq!(
                    format!("{indexed:?}"),
                    format!("{every:?}"),
                    "seed {seed}, rows {ds}..{de} of {len}"
                );
            }
        }
        // the cases plan tasks, and the index leaves rules out
        assert!(planned > 1_000 && skipped > 1_000, "{planned} {skipped}");
    }

    /// The index and each iteration's list of rules are charged to the run's budget
    /// while they are held, and refused when they do not fit.
    #[test]
    fn rule_index_and_candidates_are_charged() {
        let mut r = Rng(17);
        let rules: Vec<CRule> = (0..400).map(|_| rule(&mut r)).collect();
        let tight = Budget::new(Some(64));
        assert!(RuleIndex::new_with(&rules, &tight, None).is_err());
        let budget = Budget::unlimited();
        let index = RuleIndex::new_with(&rules, &budget, None).unwrap();
        let after_index = budget.used();
        assert!(after_index > 0);
        let mut g = Graph::default();
        g.add_batch((0..20).map(|i| [1, 100 + i % 12, 2]));
        let (list, held) = index.candidates(&g, 0, &budget).unwrap().unwrap();
        assert!(!list.is_empty());
        assert!(budget.used() > after_index);
        drop((list, held));
        assert_eq!(budget.used(), after_index);
        drop(index);
        assert_eq!(budget.used(), 0);
        let small = Budget::new(Some(1 << 20));
        let index = RuleIndex::new_with(&rules, &small, None).unwrap();
        let _rest = Held::try_new(&small, small.available()).unwrap();
        assert!(index.candidates(&g, 0, &small).is_err());
    }

    #[test]
    fn extract_same_as_events_charges_edge_buffer_before_growth() {
        let store = sparkles_core::store::Store::in_memory(Default::default());
        let snap = store.snapshot();
        let terms = Terms::new(snap);
        let same_as = terms
            .id_for(&oxrdf::Term::NamedNode(oxrdf::NamedNode::new_unchecked(
                crate::equiv::OWL_SAME_AS,
            )))
            .unwrap();
        let guard = crate::equiv::SameAsSchemaGuard::new(same_as, &terms).unwrap();
        let plan = crate::equiv::SameAsPlan {
            same_as,
            irreflexive: true,
            replaced: FxHashSet::default(),
            unary_eq: Vec::new(),
            plural_sensitive: Vec::new(),
            member_sensitive: Vec::new(),
            self_mode: vec![crate::equiv::SameAsSelfMode::None],
            rdf1_triple: None,
            pinned: FxHashSet::default(),
            list_ids: None,
        };
        let make_edges = || -> Vec<(usize, Vec<Triple>)> {
            vec![(
                0,
                (0..50_000u64)
                    .map(|i| [10_000 + i, same_as, 100_000 + i])
                    .collect(),
            )]
        };

        // 50,000 extracted `[u64; 2]` edges need at least 800 KiB (>= 1 MiB capacity).
        // A 256 KiB budget must deterministically refuse inside `extract_same_as_events`.
        let tight = Budget::new(Some(256 * 1024));
        let tight_limits = Limits {
            max_iterations: 1,
            max_inferred: usize::MAX,
            cancel: None,
            deadline: None,
            progress: None,
            budget: tight,
            closures: true,
            magic: None,
            sampled_planning: false,
            relations: crate::engine::RelationRows::Bounded,
            chase_mode: crate::ChaseMode::Restricted,
        };
        let mut results = make_edges();
        let err = extract_same_as_events(&mut results, &plan, &guard, &tight_limits)
            .err()
            .expect("256 KiB budget must refuse 50,000 extracted equality edges");
        assert!(
            BudgetFailure::from_anyhow(&err).is_some(),
            "expected BudgetFailure, got {err:#}"
        );

        // Under an ample budget, extraction succeeds, charges >= capacity, and releases on drop.
        let ample = Budget::new(Some(8 * 1024 * 1024));
        let ample_limits = Limits {
            budget: ample.clone(),
            ..tight_limits
        };
        let mut results_ok = make_edges();
        let (batch, held) =
            extract_same_as_events(&mut results_ok, &plan, &guard, &ample_limits).unwrap();
        assert_eq!(batch.edges.len(), 50_000);
        assert!(results_ok[0].1.is_empty());
        assert!(
            held.bytes() >= batch.edges.capacity() * size_of::<[u64; 2]>(),
            "held={} < edge_cap_bytes={}",
            held.bytes(),
            batch.edges.capacity() * size_of::<[u64; 2]>()
        );
        drop((batch, held));
        assert_eq!(ample.used(), 0);
    }
}

#[cfg(test)]
mod compiler_credit_tests;

/// A field of `/proc/self/status` in KiB, such as the peak resident set `VmHWM`, for
/// the log, or zero where there is none.
fn proc_status(field: &str) -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with(field))
                .and_then(|l| l.split_whitespace().nth(1)?.parse().ok())
        })
        .unwrap_or(0)
}

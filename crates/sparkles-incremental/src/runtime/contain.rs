//! Exact graph-language comparison for view reads. The common cases use core's
//! grant proof. For a gap, compare the whole rules, including exclusions and
//! exceptions, so a union of grants can cover a principal's pattern.

use rustc_hash::FxHashSet;
use sparkles_core::access::{
    Caller, Gap, GraphAccess, GraphRule, Graphs, Protection, triples::pattern_query,
};
use std::sync::Arc;

pub(super) fn contains(
    caller: &Arc<GraphAccess>,
    view: &Arc<GraphAccess>,
    binds: bool,
) -> Result<(), Gap> {
    if caller.read_contains_binding(view, binds).is_ok() {
        return Ok(());
    }
    let view = view.settled();
    if !graphs(&caller.read, &view.read) {
        return Err(Gap::Graphs);
    }
    let Some(c) = caller.triples.as_ref() else {
        return Ok(());
    };
    for rule in c.rules.iter().filter(|r| !r.read.is_all()) {
        let v = view.triples.as_ref().ok_or(Gap::Protections)?;
        let other = v
            .rules
            .iter()
            .find(|r| r.protection == rule.protection)
            .ok_or(Gap::Protections)?;
        if other.read.is_all() || !graphs(&rule.read, &other.read) {
            return Err(Gap::Protections);
        }
        if rule.protection.pattern.is_some() {
            if binds || !stable(&rule.protection, &c.caller) {
                return Err(Gap::Evaluation);
            }
            if c.caller != v.caller {
                return Err(Gap::CallerPattern);
            }
        }
    }
    Ok(())
}

/// A missing caller binding makes the pattern match nothing. A grouped
/// subquery can also be stable when the protection projects only group
/// keys. In particular a tie in MIN/MAX cannot change those keys. Reject
/// any filter, join, slice or other use of the chosen aggregate spelling.
pub(super) fn stable(p: &Protection, caller: &Caller) -> bool {
    use spargebra::algebra::{
        AggregateExpression, AggregateFunction, Expression, GraphPattern as G,
    };
    if p.stable() {
        return true;
    }
    let Some(pattern) = p.pattern.as_deref() else {
        return true;
    };
    let Some((query, _)) = pattern_query(p, pattern, caller) else {
        return true;
    };
    let Ok(spargebra::Query::Select {
        dataset: None,
        pattern,
        ..
    }) = sparkles_core::sparql::parse_query(&query, None, &[])
    else {
        return false;
    };
    let G::Distinct { inner } = &pattern else {
        return false;
    };
    let G::Project {
        inner,
        variables: output,
    } = inner.as_ref()
    else {
        return false;
    };
    let mut node = inner.as_ref();
    loop {
        match node {
            G::Project { inner, .. } => node = inner,
            G::Extend {
                inner,
                variable,
                expression: Expression::Variable(_),
            } if !output.contains(variable) => node = inner,
            G::Group {
                inner,
                variables,
                aggregates,
            } => {
                if !output.iter().all(|v| variables.contains(v))
                    || !aggregates.iter().all(|(_, a)| {
                        matches!(
                            a,
                            AggregateExpression::FunctionCall {
                                name: AggregateFunction::Min | AggregateFunction::Max,
                                expr: Expression::Variable(_),
                                ..
                            }
                        )
                    })
                {
                    return false;
                }
                // Check the group's input with core's property-function
                // allowlist, using the parsed, fully expanded basic pattern.
                if !matches!(inner.as_ref(), G::Bgp { .. }) {
                    return false;
                }
                let mut input = p.clone();
                input.pattern = Some(inner.to_string());
                return input.stable();
            }
            _ => return false,
        }
    }
}

fn graphs(caller: &Graphs, view: &Graphs) -> bool {
    match (caller, view) {
        (Graphs::All, _) => true,
        (_, Graphs::All) => false,
        (Graphs::Only(c), Graphs::Only(v)) => {
            (!v.default_graph || c.default_graph)
                && (!v.blank_nodes || c.blank_nodes)
                && v.iris.iter().all(|i| !v.matches_iri(i) || c.matches_iri(i))
                && (v.patterns.is_empty() || iri_subset(v, c))
        }
    }
}

/// Each position is a suffix of a literal name or glob. A star loops on
/// any character and can also advance without consuming one. The sorted
/// union of reachable positions determines every match in both rules.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct Position<'a> {
    // Equal suffixes of different rules must retain distinct acceptance states.
    pattern: usize,
    suffix: &'a str,
    glob: bool,
}

impl<'a> Position<'a> {
    fn add(self, state: &mut Vec<Self>) {
        state.push(self);
        if self.glob && self.suffix.starts_with('*') {
            state.push(Self {
                suffix: self.suffix.trim_start_matches('*'),
                ..self
            });
        }
    }
}

fn iri_subset(view: &GraphRule, caller: &GraphRule) -> bool {
    let mut start = Vec::new();
    for rule in [view, caller] {
        for suffix in rule
            .patterns
            .iter()
            .chain(&rule.excluded)
            .chain(rule.guards.iter().map(|g| &g.pattern))
        {
            Position {
                pattern: start.len(),
                suffix,
                glob: true,
            }
            .add(&mut start);
        }
        for suffix in rule
            .iris
            .iter()
            .chain(&rule.protected)
            .chain(rule.guards.iter().flat_map(|g| &g.exempt))
        {
            Position {
                pattern: start.len(),
                suffix,
                glob: false,
            }
            .add(&mut start);
        }
    }
    start.sort_unstable();
    start.dedup();
    let mut seen = FxHashSet::default();
    let mut pending = vec![(start, String::new())];
    while let Some((state, word)) = pending.pop() {
        if !seen.insert(state.clone()) {
            continue;
        }
        if view.matches_iri(&word) && !caller.matches_iri(&word) {
            return false;
        }
        // All characters other than the next literals have identical
        // transitions. Keep a representative to use GraphRule's own matcher.
        let mut alphabet: FxHashSet<_> = state
            .iter()
            .filter_map(|p| p.suffix.chars().next())
            .collect();
        if let Some(other) = ('a'..=char::MAX)
            .chain('\0'..'a')
            .find(|x| !alphabet.contains(x))
        {
            alphabet.insert(other);
        }
        for ch in alphabet {
            let mut next = Vec::new();
            for &pos in &state {
                if pos.glob && pos.suffix.starts_with('*') {
                    pos.add(&mut next);
                } else if let Some(suffix) = pos.suffix.strip_prefix(ch) {
                    Position { suffix, ..pos }.add(&mut next);
                }
            }
            next.sort_unstable();
            next.dedup();
            if !next.is_empty() && !seen.contains(&next) {
                pending.push((next, format!("{word}{ch}")));
            }
        }
    }
    true
}

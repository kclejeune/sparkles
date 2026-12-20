//! Exact graph-language comparison for view reads. The common cases use core's
//! grant proof. For a gap, compare the whole rules, including exclusions and
//! exceptions, so a union of grants can cover a principal's pattern.

use rustc_hash::FxHashSet;
use sparkles_core::access::{
    Caller, Gap, GraphAccess, GraphRule, Graphs, Protection, triples::pattern_query,
};
use std::rc::Rc;
use std::sync::Arc;

// Bound the whole comparison, including protection lifts. Count a state
// when enqueued so duplicate paths cannot fill the pending stack.
const MAX_STATES: usize = 4096;
const MAX_BYTES: usize = 8 << 20;
const MAX_STEPS: usize = 4 << 20;
const MAX_POSITIONS: usize = 8192;

pub(super) struct Search<'a> {
    check: &'a dyn Fn() -> bool,
    states: usize,
    bytes: usize,
    steps: usize,
    pub(super) interrupted: bool,
}

impl<'a> Search<'a> {
    pub(super) fn new(check: &'a dyn Fn() -> bool) -> Self {
        Self {
            check,
            states: 0,
            bytes: 0,
            steps: 0,
            interrupted: false,
        }
    }

    fn poll(&mut self, steps: usize) -> Result<(), Gap> {
        self.steps = self.steps.saturating_add(steps);
        self.interrupted |= !(self.check)();
        if self.interrupted || self.steps > MAX_STEPS {
            return Err(Gap::Graphs);
        }
        Ok(())
    }

    fn admit(&mut self, state: &[Position<'_>], word_bytes: usize) -> Result<(), Gap> {
        // Include the shared slice header, hash table and stack capacity.
        self.bytes = self
            .bytes
            .saturating_add(std::mem::size_of_val(state) + word_bytes + 256);
        self.states += 1;
        if self.states > MAX_STATES || self.bytes > MAX_BYTES {
            return Err(Gap::Graphs);
        }
        Ok(())
    }
}

pub(super) fn contains(
    caller: &Arc<GraphAccess>,
    view: &Arc<GraphAccess>,
    binds: bool,
    search: &mut Search<'_>,
) -> Result<(), Gap> {
    // The exact graph-language fallback cannot prove a triple-level policy.
    if caller.read.requires_support() && !view.read.requires_support() {
        return Err(Gap::Protections);
    }
    if caller.read_contains_binding(view, binds).is_ok() {
        return Ok(());
    }
    let view = view.settled();
    if !graphs(&caller.read, &view.read, search)? {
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
        if other.read.is_all() || !graphs(&rule.read, &other.read, search)? {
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

fn graphs(caller: &Graphs, view: &Graphs, search: &mut Search<'_>) -> Result<bool, Gap> {
    Ok(match (caller, view) {
        (Graphs::All, _) => true,
        (_, Graphs::All) => false,
        (Graphs::Only(c), Graphs::Only(v)) => {
            (!v.default_graph || c.default_graph)
                && (!v.blank_nodes || c.blank_nodes)
                && v.iris.iter().all(|i| !v.matches_iri(i) || c.matches_iri(i))
                && (v.patterns.is_empty() || iri_subset(v, c, search)?)
        }
    })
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

fn iri_subset<'a>(
    view: &'a GraphRule,
    caller: &'a GraphRule,
    search: &mut Search<'_>,
) -> Result<bool, Gap> {
    let mut start = Vec::new();
    // Bound even the transient alphabet and successor buffers. A pattern
    // has at most one active position per suffix after deduplication.
    let mut positions = 0usize;
    let mut pattern = 0;
    let mut add = |suffix: &'a str, glob: bool| -> Result<(), Gap> {
        search.poll(1)?;
        positions = positions.saturating_add(suffix.len() + 1);
        if positions > MAX_POSITIONS {
            return Err(Gap::Graphs);
        }
        Position {
            pattern,
            suffix,
            glob,
        }
        .add(&mut start);
        pattern += 1;
        Ok(())
    };
    // The first two ranges are the positive globs. Exact view names
    // were checked separately, so only view globs can witness a gap.
    for suffix in &view.patterns {
        add(suffix, true)?;
    }
    for suffix in &caller.patterns {
        add(suffix, true)?;
    }
    for rule in [view, caller] {
        for suffix in rule
            .excluded
            .iter()
            .chain(rule.guards.iter().map(|g| &g.pattern))
        {
            add(suffix, true)?;
        }
        for suffix in rule
            .iris
            .iter()
            .chain(&rule.protected)
            .chain(rule.guards.iter().flat_map(|g| &g.exempt))
        {
            add(suffix, false)?;
        }
    }
    let view_end = view.patterns.len();
    let grant_end = view_end + caller.patterns.len();
    start.sort_unstable();
    search.admit(&start, 0)?;
    let start: Rc<[Position<'_>]> = start.into();
    let mut seen = FxHashSet::default();
    seen.insert(start.clone());
    let mut pending = vec![(start, String::new())];
    while let Some((state, word)) = pending.pop() {
        search.poll(state.len())?;
        if view.matches_iri(&word) && !caller.matches_iri(&word) {
            return Ok(false);
        }
        // A trailing star admits every continuation if no caller
        // restriction can still match this prefix.
        if state.last().is_some_and(|p| p.pattern < grant_end)
            && state
                .iter()
                .any(|p| p.pattern >= view_end && p.suffix == "*")
        {
            continue;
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
        let mut next = Vec::new();
        for ch in alphabet {
            search.poll(state.len())?;
            next.clear();
            for &pos in state.iter() {
                if pos.glob && pos.suffix.starts_with('*') {
                    pos.add(&mut next);
                } else if let Some(suffix) = pos.suffix.strip_prefix(ch) {
                    Position { suffix, ..pos }.add(&mut next);
                }
            }
            if next.first().is_none_or(|p| p.pattern >= view_end) {
                continue;
            }
            next.sort_unstable();
            next.dedup();
            if !seen.contains(next.as_slice()) {
                search.admit(&next, word.len() + ch.len_utf8())?;
                let shared: Rc<[_]> = next.as_slice().into();
                seen.insert(shared.clone());
                let mut prefix = String::with_capacity(word.len() + ch.len_utf8());
                prefix.push_str(&word);
                prefix.push(ch);
                pending.push((shared, prefix));
            }
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supported_caller_cannot_read_unrestricted_inferences() {
        use std::sync::Arc;
        let graphs = Graphs::All.without_iri("urn:agent");
        let unrestricted = Arc::new(GraphAccess::graphs(graphs.clone(), Graphs::none()));
        let supported = Arc::new(GraphAccess::graphs(graphs.supported(), Graphs::none()));
        let compare = |a: &Arc<GraphAccess>, b: &Arc<GraphAccess>| {
            contains(a, b, false, &mut Search::new(&|| true))
        };
        assert_eq!(compare(&supported, &unrestricted), Err(Gap::Protections));
        assert_eq!(compare(&supported, &supported), Ok(()));
        assert_eq!(compare(&unrestricted, &supported), Ok(()));
    }

    #[test]
    fn overlapping_infix_patterns_exhaust_a_bounded_search() {
        // Each letter seen before the final Z adds an independently active
        // suffix. Inclusion holds, but proving it would explore 2^20 subsets.
        let rule =
            |middle: &str| GraphRule::new(('a'..='t').map(|c| format!("urn:*{c}*{middle}Z")), &[]);
        let mut search = Search::new(&|| true);
        assert_eq!(
            iri_subset(&rule("W*"), &rule(""), &mut search),
            Err(Gap::Graphs)
        );
        assert!(search.states <= MAX_STATES + 1);
        assert!(search.bytes > MAX_BYTES || search.states > MAX_STATES || search.steps > MAX_STEPS);
    }
}

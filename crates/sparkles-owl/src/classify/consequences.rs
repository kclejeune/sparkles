//! The named consequences that two classifications of an ontology do not share (roadmap
//! items 1730 and 1731): the subsumptions between named classes, the classes with no
//! instances and the named types of individuals, over the signature of the first.
//!
//! An edit is conservative over a vocabulary when the axioms after it entail the same
//! about the old names as the axioms before it. [`compare`] decides that for the
//! consequences a classification answers, so a change without a difference here can still
//! change an entailment that names a class expression, a property hierarchy or a property
//! assertion. The same comparison evaluates a retrieval slice against its ontology, where
//! the slice stands in the place of the edited ontology.
//!
//! Each difference is reported once in the form that implies the others. A class that
//! becomes unsatisfiable is below every class, so only `C ⊑ owl:Nothing` is reported for
//! it, and when only one side is consistent the comparison reports only that.

use super::{BOTTOM_NODE, Saturation, TOP_NODE, Taxonomy};
use crate::vocab;

/// A consequence over the names of the signature.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Consequence<'a> {
    /// the ontology has no model, so it entails everything
    Inconsistent,
    /// the class has no instances in any model
    Unsatisfiable(&'a str),
    /// every instance of the first class is one of the second
    SubClassOf(&'a str, &'a str),
    /// the individual is an instance of the class
    Type(&'a str, &'a str),
}

/// A consequence that one side has and the other lacks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Difference<'a> {
    /// whether the second side has it, and not the first
    pub added: bool,
    pub consequence: Consequence<'a>,
}

/// The names two sides are compared over, each list sorted and without repeats.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Signature {
    pub classes: Vec<String>,
    pub individuals: Vec<String>,
}

/// The controls of a capture or a comparison: `poll` is asked regularly and its error
/// ends the work, and `charge` admits the bytes by which the work's peak grows before they
/// are allocated.
pub struct Controls<'c, E> {
    poll: &'c mut dyn FnMut() -> Result<(), E>,
    charge: &'c mut dyn FnMut(u64) -> Result<(), E>,
    live: u64,
    peak: u64,
    steps: u32,
}

/// How many steps pass between two polls.
const POLL_EVERY: u32 = 1024;

impl<'c, E> Controls<'c, E> {
    pub fn new(
        poll: &'c mut dyn FnMut() -> Result<(), E>,
        charge: &'c mut dyn FnMut(u64) -> Result<(), E>,
    ) -> Self {
        Controls {
            poll,
            charge,
            live: 0,
            peak: 0,
            steps: 0,
        }
    }

    fn step(&mut self) -> Result<(), E> {
        self.steps = self.steps.wrapping_add(1);
        if self.steps.is_multiple_of(POLL_EVERY) {
            (self.poll)()?;
        }
        Ok(())
    }

    fn grow(&mut self, bytes: usize) -> Result<(), E> {
        self.live = self.live.saturating_add(bytes as u64);
        if self.live > self.peak {
            (self.charge)(self.live - self.peak)?;
            self.peak = self.live;
        }
        Ok(())
    }

    /// Admits the growth of a vector that is about to take one more element, with the old
    /// buffer held while it moves.
    fn slot<T>(&mut self, v: &Vec<T>) -> Result<(), E> {
        if v.len() == v.capacity() {
            let next = v.capacity().saturating_mul(2).max(4);
            self.grow(next.saturating_mul(size_of::<T>()))?;
        }
        Ok(())
    }
}

impl Signature {
    /// The classes of a taxonomy, `owl:Thing` and `owl:Nothing` left out.
    pub fn of_classes<E>(t: &Taxonomy, c: &mut Controls<'_, E>) -> Result<Signature, E> {
        let mut classes: Vec<String> = Vec::new();
        for class in t.classes() {
            c.step()?;
            c.grow(class.as_str().len())?;
            c.slot(&classes)?;
            classes.push(class.as_str().to_string());
        }
        classes.sort_unstable();
        classes.dedup();
        Ok(Signature {
            classes,
            individuals: Vec::new(),
        })
    }

    fn class(&self, iri: &str) -> Option<u32> {
        self.classes
            .binary_search_by(|c| c.as_str().cmp(iri))
            .ok()
            .map(|i| i as u32)
    }
}

/// The named types of the individuals of a saturated run, as places in
/// [`Signature::classes`]. A type outside the signature is left out.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NamedTypes {
    rows: Vec<(String, Vec<u32>)>,
}

impl NamedTypes {
    /// The types of every named individual of the last run of `s`, or of those among
    /// `only`, a sorted list. The caller admits the saturation's
    /// [`description_memory`](Saturation::description_memory) for the walk. `Ok(None)` when
    /// the saturation holds no answer to read them from.
    pub fn capture<E>(
        s: &Saturation,
        signature: &Signature,
        only: Option<&[String]>,
        c: &mut Controls<'_, E>,
    ) -> Result<Option<NamedTypes>, E> {
        let mut rows: Vec<(String, Vec<u32>)> = Vec::new();
        let mut failed: Option<E> = None;
        let visited = s.visit_realization(&mut |individual, types| {
            let mut take = || -> Result<(), E> {
                c.step()?;
                if only.is_some_and(|o| o.binary_search_by(|i| i.as_str().cmp(individual)).is_err())
                {
                    return Ok(());
                }
                let mut of: Vec<u32> = Vec::new();
                for t in types.by_ref() {
                    c.step()?;
                    if let Some(id) = signature.class(t) {
                        c.slot(&of)?;
                        of.push(id);
                    }
                }
                of.sort_unstable();
                of.dedup();
                c.grow(individual.len())?;
                c.slot(&rows)?;
                rows.push((individual.to_string(), of));
                Ok(())
            };
            match take() {
                Ok(()) => true,
                Err(e) => {
                    failed = Some(e);
                    false
                }
            }
        });
        if let Some(e) = failed {
            return Err(e);
        }
        if !matches!(visited, Some(Some(_))) {
            return Ok(None);
        }
        rows.sort_unstable();
        // an individual met more than once has the types of every meeting
        rows.dedup_by(|next, kept| {
            let same = next.0 == kept.0;
            if same {
                kept.1.append(&mut next.1);
                kept.1.sort_unstable();
                kept.1.dedup();
            }
            same
        });
        Ok(Some(NamedTypes { rows }))
    }

    /// The individuals, sorted.
    pub fn individuals(&self) -> impl ExactSizeIterator<Item = &str> {
        self.rows.iter().map(|(i, _)| i.as_str())
    }

    fn of(&self, individual: &str) -> Option<&[u32]> {
        self.rows
            .binary_search_by(|(i, _)| i.as_str().cmp(individual))
            .ok()
            .map(|at| self.rows[at].1.as_slice())
    }
}

/// One side of a comparison.
#[derive(Clone, Copy, Debug)]
pub struct Side<'a> {
    pub consistent: bool,
    pub taxonomy: &'a Taxonomy,
    pub types: &'a NamedTypes,
}

/// The classes of the signature by the taxonomy node that holds them.
struct Members {
    /// the node of each class of the signature, or `None` for a class the side lacks
    node: Vec<Option<u32>>,
    /// where the classes of each node start in `classes`, with the end after the last
    start: Vec<u32>,
    classes: Vec<u32>,
}

impl Members {
    fn of<E>(t: &Taxonomy, s: &Signature, c: &mut Controls<'_, E>) -> Result<Members, E> {
        let (n, k) = (t.nodes().len(), s.classes.len());
        c.grow(
            k.saturating_mul(size_of::<Option<u32>>() + size_of::<u32>())
                .saturating_add((n + 1).saturating_mul(2 * size_of::<u32>())),
        )?;
        let mut node = Vec::with_capacity(k);
        let mut start = vec![0u32; n + 1];
        for class in &s.classes {
            c.step()?;
            let at = t.node_of_iri(class).map(|n| n as u32);
            if let Some(at) = at {
                start[at as usize + 1] += 1;
            }
            node.push(at);
        }
        for i in 1..start.len() {
            c.step()?;
            start[i] += start[i - 1];
        }
        let mut next = start.clone();
        let mut classes = vec![0u32; start.last().copied().unwrap_or(0) as usize];
        for (i, at) in node.iter().enumerate() {
            c.step()?;
            if let Some(at) = at {
                let slot = &mut next[*at as usize];
                classes[*slot as usize] = i as u32;
                *slot += 1;
            }
        }
        Ok(Members {
            node,
            start,
            classes,
        })
    }

    fn at(&self, node: usize) -> &[u32] {
        &self.classes[self.start[node] as usize..self.start[node + 1] as usize]
    }

    /// The classes of the signature above class `i`, itself left out, sorted, or `None`
    /// when the class is unsatisfiable. A class the side lacks is constrained by nothing,
    /// so only the classes equivalent to `owl:Thing` are above it.
    fn above<E>(
        &self,
        t: &Taxonomy,
        i: u32,
        c: &mut Controls<'_, E>,
    ) -> Result<Option<Vec<u32>>, E> {
        let node = self.node[i as usize].map(|n| n as usize);
        if node == Some(BOTTOM_NODE) {
            return Ok(None);
        }
        let mut nodes = match node {
            Some(n) => {
                let Controls {
                    poll,
                    charge,
                    live,
                    peak,
                    ..
                } = &mut *c;
                t.ancestors_checked(
                    n,
                    || (**poll)(),
                    |bytes| {
                        *live = live.saturating_add(bytes);
                        if *live > *peak {
                            (**charge)(*live - *peak)?;
                            *peak = *live;
                        }
                        Ok(())
                    },
                )?
            }
            None => Vec::new(),
        };
        c.grow((nodes.len() + 2).saturating_mul(size_of::<usize>()))?;
        nodes.extend(node);
        nodes.push(TOP_NODE);
        nodes.sort_unstable();
        nodes.dedup();
        let mut out: Vec<u32> = Vec::new();
        for n in nodes {
            for &d in self.at(n) {
                c.step()?;
                if d != i {
                    c.slot(&out)?;
                    out.push(d);
                }
            }
        }
        out.sort_unstable();
        Ok(Some(out))
    }
}

/// Calls `emit` with each consequence over `signature` that one side has and the other
/// lacks: the classes in the signature's order with the unsatisfiable ones reported alone,
/// then the individuals. The signature must be the names that count, such as those of the
/// ontology before an edit, so that new names never differ.
pub fn compare<'s, E>(
    signature: &'s Signature,
    before: Side<'_>,
    after: Side<'_>,
    c: &mut Controls<'_, E>,
    emit: &mut dyn FnMut(Difference<'s>) -> Result<(), E>,
) -> Result<(), E> {
    (c.poll)()?;
    if before.consistent != after.consistent {
        return emit(Difference {
            added: before.consistent,
            consequence: Consequence::Inconsistent,
        });
    }
    if !before.consistent {
        return Ok(());
    }
    let name = |i: u32| signature.classes[i as usize].as_str();
    let old = Members::of(before.taxonomy, signature, c)?;
    let new = Members::of(after.taxonomy, signature, c)?;
    let held = c.live;
    for i in 0..signature.classes.len() as u32 {
        c.step()?;
        let was = old.above(before.taxonomy, i, c)?;
        let is = new.above(after.taxonomy, i, c)?;
        match (was, is) {
            (None, None) => {}
            (None, Some(_)) | (Some(_), None) => emit(Difference {
                added: new.node[i as usize] == Some(BOTTOM_NODE as u32),
                consequence: Consequence::Unsatisfiable(name(i)),
            })?,
            (Some(was), Some(is)) => differ(&was, &is, c, &mut |added, d| {
                emit(Difference {
                    added,
                    consequence: Consequence::SubClassOf(name(i), name(d)),
                })
            })?,
        }
        // the lists of one class are freed before the next
        c.live = held;
    }
    for individual in &signature.individuals {
        c.step()?;
        // an individual the side lacks has the types that everything has
        let was = before
            .types
            .of(individual)
            .unwrap_or_else(|| old.at(TOP_NODE));
        let is = after
            .types
            .of(individual)
            .unwrap_or_else(|| new.at(TOP_NODE));
        differ(was, is, c, &mut |added, d| {
            emit(Difference {
                added,
                consequence: Consequence::Type(individual, name(d)),
            })
        })?;
    }
    Ok(())
}

/// Calls `f` with each number that only one of two sorted lists holds, and whether it is
/// the second.
fn differ<E>(
    was: &[u32],
    is: &[u32],
    c: &mut Controls<'_, E>,
    f: &mut dyn FnMut(bool, u32) -> Result<(), E>,
) -> Result<(), E> {
    let (mut i, mut j) = (0, 0);
    loop {
        c.step()?;
        match (was.get(i), is.get(j)) {
            (None, None) => return Ok(()),
            (Some(a), Some(b)) if a == b => {
                i += 1;
                j += 1;
            }
            (Some(&a), b) if b.is_none_or(|&b| a < b) => {
                f(false, a)?;
                i += 1;
            }
            (_, Some(&b)) => {
                f(true, b)?;
                j += 1;
            }
            (Some(_), None) => unreachable!("the third arm takes a lone first number"),
        }
    }
}

impl std::fmt::Display for Consequence<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Consequence::Inconsistent => f.write_str("the ontology is inconsistent"),
            Consequence::Unsatisfiable(c) => {
                write!(f, "SubClassOf(<{c}> <{}>)", vocab::OWL_NOTHING)
            }
            Consequence::SubClassOf(c, d) => write!(f, "SubClassOf(<{c}> <{d}>)"),
            Consequence::Type(i, c) => write!(f, "ClassAssertion(<{c}> <{i}>)"),
        }
    }
}

#[cfg(test)]
mod tests;

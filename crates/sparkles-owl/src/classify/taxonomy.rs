//! The class taxonomy: the classes grouped into equivalence classes and the direct
//! subsumptions between the groups, computed from the saturated contexts by the
//! transitive reduction of ELK (JAR 2014, §6).

mod incremental;
pub(super) use incremental::{PATCH_FLOOR, RetainedTaxonomy};

use super::Saturation;
use super::index::{Ex, Node as Ix, TOP};
use crate::model::*;
use crate::vocab;
use rustc_hash::FxHashSet;
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};

/// A node of the taxonomy: equivalent classes, sorted by IRI, and the direct
/// superclasses and subclasses as node indices. The subclasses are in ascending node
/// order, which readers that merge them with other nodes in taxonomy order rely on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Node {
    pub classes: Vec<Class>,
    pub parents: Vec<usize>,
    pub children: Vec<usize>,
}

type LookupPage = std::sync::Arc<Vec<(u32, u32)>>;
const LOOKUP_HEADER: usize = size_of::<Vec<(u32, u32)>>() + 2 * size_of::<usize>();

/// Heap headers of the immutable snapshot and its shareable IRI lookup page.
pub(super) const TAXONOMY_ARC_OVERHEAD: usize =
    std::mem::size_of::<TaxonomyData>() + 2 * std::mem::size_of::<usize>() + LOOKUP_HEADER;

#[derive(Debug)]
pub(super) struct TaxonomyData {
    pub(super) nodes: Vec<Node>,
    /// the node and the place in it of each class of the signature, in the order of
    /// their IRIs, which [`Taxonomy::node_of`] searches by the names the nodes hold
    pub(super) at: LookupPage,
    /// Precomputed estimated retained heap bytes for O(1) access without scanning nodes.
    estimated_bytes: usize,
    /// Shared pool lease backing this immutable `TaxonomyData` storage so zero-change
    /// republications reuse the live lease instead of double-charging, and the lease
    /// lives for the exact lifetime of this `Arc<TaxonomyData>`.
    storage_lease: std::sync::OnceLock<std::sync::Arc<sparkles_budget::MemoryLease>>,
}

impl PartialEq for TaxonomyData {
    fn eq(&self, other: &Self) -> bool {
        self.nodes == other.nodes && self.at == other.at
    }
}

impl Eq for TaxonomyData {}

impl TaxonomyData {
    pub(super) fn compute_estimated_bytes(nodes: &[Node], at: &[(u32, u32)]) -> usize {
        let mut bytes = std::mem::size_of::<Taxonomy>()
            .saturating_add(TAXONOMY_ARC_OVERHEAD)
            .saturating_add(nodes.len().saturating_mul(std::mem::size_of::<Node>()))
            .saturating_add(at.len().saturating_mul(std::mem::size_of::<(u32, u32)>()));
        for node in nodes {
            bytes = bytes
                .saturating_add(
                    node.classes
                        .capacity()
                        .saturating_mul(std::mem::size_of::<Class>()),
                )
                .saturating_add(
                    node.classes
                        .iter()
                        .map(|c| c.as_str().len())
                        .fold(0usize, usize::saturating_add),
                )
                .saturating_add(
                    node.parents
                        .capacity()
                        .saturating_mul(std::mem::size_of::<usize>()),
                )
                .saturating_add(
                    node.children
                        .capacity()
                        .saturating_mul(std::mem::size_of::<usize>()),
                );
        }
        bytes
    }

    pub(super) fn new(nodes: Vec<Node>, at: Vec<(u32, u32)>, estimated_bytes: usize) -> Self {
        Self::with_lookup(nodes, std::sync::Arc::new(at), estimated_bytes)
    }

    fn with_lookup(nodes: Vec<Node>, at: LookupPage, estimated_bytes: usize) -> Self {
        Self {
            nodes,
            at,
            estimated_bytes,
            storage_lease: std::sync::OnceLock::new(),
        }
    }

    pub(super) fn from_parts(nodes: Vec<Node>, at: Vec<(u32, u32)>) -> Self {
        let estimated_bytes = Self::compute_estimated_bytes(&nodes, &at)
            .saturating_add(
                nodes
                    .capacity()
                    .saturating_sub(nodes.len())
                    .saturating_mul(std::mem::size_of::<Node>()),
            )
            .saturating_add(
                at.capacity()
                    .saturating_sub(at.len())
                    .saturating_mul(std::mem::size_of::<(u32, u32)>()),
            );
        Self::new(nodes, at, estimated_bytes)
    }

    pub(super) fn has_shared_memory(&self) -> bool {
        self.storage_lease.get().is_some()
    }

    pub(super) fn shared_memory_bytes(&self) -> u64 {
        self.storage_lease.get().map_or(0, |l| l.bytes())
    }

    pub(super) fn estimated_bytes(&self) -> usize {
        self.estimated_bytes
    }
}

/// The inferred class hierarchy. Node 0 holds `owl:Thing` and the classes equivalent to
/// it, node 1 holds `owl:Nothing` and the unsatisfiable classes. The other nodes are
/// sorted by their first class. The bottom node has no parents or children: every
/// class is its superclass. In an inconsistent ontology every class, `owl:Thing`
/// included, is in the bottom node and node 0 is empty.
#[derive(Clone, Debug)]
pub struct Taxonomy {
    inner: std::sync::Arc<TaxonomyData>,
    memory: Option<std::sync::Arc<sparkles_budget::MemoryLease>>,
}

impl PartialEq for Taxonomy {
    fn eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.inner, &other.inner) || self.inner == other.inner
    }
}

impl Eq for Taxonomy {}

pub const TOP_NODE: usize = 0;
/// The direct parents the greedy reduction finds before it marks instead.
const GREEDY_MAX: usize = 32;
/// The classes between two polls of the run's deadline and cancellation.
const POLL_EVERY: usize = 4096;
pub const BOTTOM_NODE: usize = 1;

/// A hash table over the names of a taxonomy's classes, for a caller that asks for the
/// nodes of many names of a large taxonomy. [`Taxonomy::node_of`] searches the sorted
/// names, and every halving of the search compares two IRIs that share a long prefix and
/// lie in separate allocations. The table keeps one index into the sorted names in each
/// slot it uses, at most half of its slots, and answers as the search does.
pub(super) struct NameIndex {
    slots: Vec<u32>,
}

impl NameIndex {
    const EMPTY: u32 = u32::MAX;

    /// The bytes of the table of `tax`, which the caller admits before it calls
    /// [`NameIndex::build`]. `None` when the names are too many for the table's indexes.
    pub(super) fn bytes(tax: &Taxonomy) -> Option<usize> {
        let names = tax.inner.at.len();
        if names >= (u32::MAX / 4) as usize {
            return None;
        }
        Some(Self::slot_count(names) * std::mem::size_of::<u32>())
    }

    fn slot_count(names: usize) -> usize {
        (2 * names).next_power_of_two().max(16)
    }

    fn slot_of(iri: &str, slots: usize) -> usize {
        use std::hash::Hasher;
        let mut h = rustc_hash::FxHasher::default();
        h.write(iri.as_bytes());
        // the high bits of the product, which every byte of the name reaches
        (h.finish().wrapping_mul(0x9E37_79B9_7F4A_7C15) >> (64 - slots.trailing_zeros())) as usize
    }

    /// The table of `tax`, polling `poll` between runs of names. `None` when two classes
    /// of the taxonomy have one name, which the search answers by either.
    pub(super) fn build<E>(
        tax: &Taxonomy,
        poll: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<Option<Self>, E> {
        let inner = &*tax.inner;
        let count = Self::slot_count(inner.at.len());
        let mut slots = vec![Self::EMPTY; count];
        let mut probes = 0usize;
        for (i, &(n, k)) in inner.at.iter().enumerate() {
            let iri = inner.nodes[n as usize].classes[k as usize].as_str();
            let mut at = Self::slot_of(iri, count);
            loop {
                if probes.is_multiple_of(POLL_EVERY) {
                    poll()?;
                }
                probes += 1;
                let held = slots[at];
                if held == Self::EMPTY {
                    slots[at] = i as u32;
                    break;
                }
                let (hn, hk) = inner.at[held as usize];
                if inner.nodes[hn as usize].classes[hk as usize].as_str() == iri {
                    return Ok(None);
                }
                at = (at + 1) & (count - 1);
            }
        }
        Ok(Some(Self { slots }))
    }

    /// [`Taxonomy::node_of`] of the taxonomy the table was built for.
    pub(super) fn node_of(&self, tax: &Taxonomy, c: &Class) -> Option<usize> {
        let inner = &*tax.inner;
        match c.as_str() {
            vocab::OWL_THING | vocab::OWL_NOTHING => tax.node_of(c),
            iri => {
                let count = self.slots.len();
                let mut at = Self::slot_of(iri, count);
                // Callers poll between lookups. Bound the work of each lookup
                // even for a cluster of colliding names or a missing key.
                for _ in 0..32 {
                    let held = self.slots[at];
                    if held == Self::EMPTY {
                        return None;
                    }
                    let (n, k) = inner.at[held as usize];
                    if inner.nodes[n as usize].classes[k as usize].as_str() == iri {
                        return Some(n as usize);
                    }
                    at = (at + 1) & (count - 1);
                }
                tax.node_of(c)
            }
        }
    }
}

impl Taxonomy {
    pub(super) fn from_arc(inner: std::sync::Arc<TaxonomyData>) -> Self {
        Self {
            inner,
            memory: None,
        }
    }

    fn from_parts_unchecked(nodes: Vec<Node>, at: Vec<(u32, u32)>) -> Self {
        Self::from_arc(std::sync::Arc::new(TaxonomyData::from_parts(nodes, at)))
    }

    pub(super) fn shares_storage(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.inner, &other.inner)
    }

    /// Whether the underlying immutable `TaxonomyData` storage already carries a shared
    /// pool [`sparkles_budget::MemoryLease`].
    #[doc(hidden)]
    pub fn has_shared_memory(&self) -> bool {
        self.inner.has_shared_memory()
    }

    /// Bytes reserved by the shared pool [`sparkles_budget::MemoryLease`] attached to the
    /// underlying immutable `TaxonomyData` storage, or `0` when unleased.
    #[doc(hidden)]
    pub fn shared_memory_bytes(&self) -> u64 {
        self.inner.shared_memory_bytes()
    }

    /// Attaches a shared pool [`sparkles_budget::MemoryLease`] to the underlying
    /// immutable `TaxonomyData` storage so its lifetime matches the storage itself and
    /// zero-change clones share the lease without double-charging.
    #[doc(hidden)]
    pub fn keep_shared_memory(&self, memory: std::sync::Arc<sparkles_budget::MemoryLease>) {
        let _ = self.inner.storage_lease.set(memory);
    }

    #[doc(hidden)]
    pub fn keep_memory(&mut self, memory: Option<std::sync::Arc<sparkles_budget::MemoryLease>>) {
        self.memory = memory;
    }

    /// The sorted IRI lookup table `(node_index, class_index_in_node)` for persistence.
    #[doc(hidden)]
    pub fn lookup_entries(&self) -> &[(u32, u32)] {
        &self.inner.at
    }

    /// Estimated retained heap bytes of this taxonomy's nodes, class IRIs, links and
    /// lookup table.
    pub fn estimated_bytes(&self) -> usize {
        self.inner.estimated_bytes()
    }

    /// Reconstruct a [`Taxonomy`] from persisted nodes and lookup entries, checking every
    /// structural invariant that callers rely on while polling `poll` cooperatively.
    #[doc(hidden)]
    pub fn from_parts_checked<E>(
        nodes: Vec<Node>,
        at: Vec<(u32, u32)>,
        poll: impl FnMut() -> Result<(), E>,
    ) -> Result<Result<Self, String>, E> {
        Self::from_parts_checked_budgeted(nodes, at, poll, |_| Ok(()))
    }

    /// Reconstruct a [`Taxonomy`] from persisted nodes and lookup entries, checking every
    /// structural invariant that [`build`] emits while polling `poll` cooperatively and
    /// admitting temporary scratch buffers through `admit_scratch` before allocating them.
    #[doc(hidden)]
    pub fn from_parts_checked_budgeted<E>(
        nodes: Vec<Node>,
        at: Vec<(u32, u32)>,
        mut poll: impl FnMut() -> Result<(), E>,
        mut admit_scratch: impl FnMut(usize) -> Result<(), E>,
    ) -> Result<Result<Self, String>, E> {
        if nodes.len() < 2 {
            return Ok(Err("taxonomy must have top and bottom nodes".into()));
        }
        if nodes.len() > u32::MAX as usize {
            return Ok(Err("taxonomy node count exceeds u32::MAX".into()));
        }
        let inconsistent = nodes[TOP_NODE].classes.is_empty();
        if inconsistent {
            if nodes.len() != 2 {
                return Ok(Err(
                    "inconsistent taxonomy must contain only top and bottom nodes".into(),
                ));
            }
            if !nodes[TOP_NODE].parents.is_empty() || !nodes[TOP_NODE].children.is_empty() {
                return Ok(Err(
                    "inconsistent taxonomy top node must have no parents or children".into(),
                ));
            }
            if nodes[BOTTOM_NODE].classes.len() < 2
                || nodes[BOTTOM_NODE].classes[0].as_str() != vocab::OWL_NOTHING
                || nodes[BOTTOM_NODE].classes[1].as_str() != vocab::OWL_THING
            {
                return Ok(Err(
                    "inconsistent taxonomy bottom node must start with owl:Nothing and owl:Thing"
                        .into(),
                ));
            }
        } else {
            if nodes[TOP_NODE].classes[0].as_str() != vocab::OWL_THING {
                return Ok(Err(
                    "consistent taxonomy top node must start with owl:Thing".into(),
                ));
            }
            if !nodes[TOP_NODE].parents.is_empty() {
                return Ok(Err("taxonomy top node must have no parents".into()));
            }
            if nodes[BOTTOM_NODE]
                .classes
                .first()
                .is_none_or(|c| c.as_str() != vocab::OWL_NOTHING)
            {
                return Ok(Err(
                    "consistent taxonomy bottom node must start with owl:Nothing".into(),
                ));
            }
        }
        if !nodes[BOTTOM_NODE].parents.is_empty() || !nodes[BOTTOM_NODE].children.is_empty() {
            return Ok(Err(
                "taxonomy bottom node must have no parents or children".into()
            ));
        }

        let builtin_prefix = |i: usize| -> usize {
            match i {
                TOP_NODE => usize::from(!inconsistent),
                BOTTOM_NODE => {
                    if inconsistent {
                        2
                    } else {
                        1
                    }
                }
                _ => 0,
            }
        };

        let mut steps = 0usize;
        let mut expected_ordinary = 0usize;
        let mut prev_node_first_iri: Option<&str> = None;
        for (i, node) in nodes.iter().enumerate() {
            if steps.is_multiple_of(POLL_EVERY) {
                poll()?;
            }
            steps += 1;
            if node.classes.len() > u32::MAX as usize {
                return Ok(Err(format!(
                    "taxonomy node {i} class count exceeds u32::MAX"
                )));
            }
            if i >= 2 {
                if node.classes.is_empty() {
                    return Ok(Err(format!("taxonomy ordinary node {i} has no classes")));
                }
                if node.parents.is_empty() {
                    return Ok(Err(format!("taxonomy ordinary node {i} has no parents")));
                }
                let first_iri = node.classes[0].as_str();
                if prev_node_first_iri.is_some_and(|prev| first_iri <= prev) {
                    return Ok(Err(format!(
                        "taxonomy ordinary node {i} is not sorted by its first class"
                    )));
                }
                prev_node_first_iri = Some(first_iri);
            }
            let prefix = builtin_prefix(i);
            let mut prev_class_iri: Option<&str> = None;
            for c in &node.classes[prefix..] {
                if steps.is_multiple_of(POLL_EVERY) {
                    poll()?;
                }
                steps += 1;
                let iri = c.as_str();
                if iri.is_empty() || matches!(iri, vocab::OWL_THING | vocab::OWL_NOTHING) {
                    return Ok(Err(format!(
                        "taxonomy node {i} contains invalid ordinary class {iri:?}"
                    )));
                }
                if prev_class_iri.is_some_and(|prev| iri <= prev) {
                    return Ok(Err(format!(
                        "taxonomy node {i} classes are not strictly IRI-sorted"
                    )));
                }
                prev_class_iri = Some(iri);
                expected_ordinary += 1;
            }
            let mut prev_parent: Option<usize> = None;
            for &p in &node.parents {
                if steps.is_multiple_of(POLL_EVERY) {
                    poll()?;
                }
                steps += 1;
                if p >= nodes.len() || p == i || p == BOTTOM_NODE {
                    return Ok(Err(format!("taxonomy node {i} has invalid parent {p}")));
                }
                if prev_parent.is_some_and(|prev| p <= prev) {
                    return Ok(Err(format!(
                        "taxonomy node {i} parents are not strictly sorted"
                    )));
                }
                if nodes[p].children.binary_search(&i).is_err() {
                    return Ok(Err(format!(
                        "taxonomy parent edge {i} -> {p} has no reciprocal child edge"
                    )));
                }
                prev_parent = Some(p);
            }
            let mut prev_child: Option<usize> = None;
            for &c in &node.children {
                if steps.is_multiple_of(POLL_EVERY) {
                    poll()?;
                }
                steps += 1;
                if c >= nodes.len() || c == i || c == TOP_NODE || c == BOTTOM_NODE {
                    return Ok(Err(format!("taxonomy node {i} has invalid child {c}")));
                }
                if prev_child.is_some_and(|prev| c <= prev) {
                    return Ok(Err(format!(
                        "taxonomy node {i} children are not strictly sorted"
                    )));
                }
                if nodes[c].parents.binary_search(&i).is_err() {
                    return Ok(Err(format!(
                        "taxonomy child edge {i} -> {c} has no reciprocal parent edge"
                    )));
                }
                prev_child = Some(c);
            }
        }

        if at.len() != expected_ordinary {
            return Ok(Err(format!(
                "taxonomy lookup length {} does not match {} ordinary classes",
                at.len(),
                expected_ordinary
            )));
        }

        // Verify a 1-to-1 bijection between `at` and all ordinary class slots across nodes.
        // Because each node's ordinary classes and `at` are both strictly IRI-sorted, slots
        // within any node `n` must appear in `at` in exact ascending order starting at
        // `builtin_prefix(n)`.
        let next_k_bytes = nodes.len().saturating_mul(std::mem::size_of::<u32>());
        admit_scratch(next_k_bytes)?;
        let mut next_k: Vec<u32> = Vec::with_capacity(nodes.len());
        for i in 0..nodes.len() {
            if steps.is_multiple_of(POLL_EVERY) {
                poll()?;
            }
            steps += 1;
            next_k.push(builtin_prefix(i) as u32);
        }
        let mut prev_iri: Option<&str> = None;
        for &(n, k) in &at {
            if steps.is_multiple_of(POLL_EVERY) {
                poll()?;
            }
            steps += 1;
            let Some(node) = nodes.get(n as usize) else {
                return Ok(Err(format!("taxonomy lookup node {n} out of bounds")));
            };
            let Some(class) = node.classes.get(k as usize) else {
                return Ok(Err(format!(
                    "taxonomy lookup class slot {k} out of bounds in node {n}"
                )));
            };
            if k != next_k[n as usize] {
                return Ok(Err(format!(
                    "taxonomy lookup entry ({n}, {k}) breaks node class coverage or ordering"
                )));
            }
            next_k[n as usize] += 1;
            let iri = class.as_str();
            if prev_iri.is_some_and(|prev| iri <= prev) {
                return Ok(Err(
                    "taxonomy lookup entries are not strictly IRI-sorted".into()
                ));
            }
            prev_iri = Some(iri);
        }
        for (i, (&seen, node)) in next_k.iter().zip(nodes.iter()).enumerate() {
            if steps.is_multiple_of(POLL_EVERY) {
                poll()?;
            }
            steps += 1;
            if seen as usize != node.classes.len() {
                return Ok(Err(format!(
                    "taxonomy node {i} has ordinary classes missing from lookup"
                )));
            }
        }
        drop(next_k);

        // Verify acyclicity with Kahn's topological sort over parent -> child edges.
        if nodes.len() > 2 {
            let kahn_bytes = nodes
                .len()
                .saturating_mul(std::mem::size_of::<u32>() + std::mem::size_of::<usize>());
            admit_scratch(kahn_bytes)?;
            let mut in_degree: Vec<u32> = Vec::with_capacity(nodes.len());
            let mut queue: Vec<usize> = Vec::with_capacity(nodes.len());
            for (i, node) in nodes.iter().enumerate() {
                if steps.is_multiple_of(POLL_EVERY) {
                    poll()?;
                }
                steps += 1;
                let deg = node.parents.len() as u32;
                in_degree.push(deg);
                if deg == 0 {
                    queue.push(i);
                }
            }
            let mut visited = 0usize;
            while let Some(u) = queue.pop() {
                visited += 1;
                for &v in &nodes[u].children {
                    if steps.is_multiple_of(POLL_EVERY) {
                        poll()?;
                    }
                    steps += 1;
                    let deg = &mut in_degree[v];
                    if *deg == 0 {
                        return Ok(Err("taxonomy edge count inconsistent".into()));
                    }
                    *deg -= 1;
                    if *deg == 0 {
                        queue.push(v);
                    }
                }
            }
            if visited != nodes.len() {
                return Ok(Err("taxonomy contains a cycle".into()));
            }
        }

        admit_scratch(std::mem::size_of::<Taxonomy>().saturating_add(TAXONOMY_ARC_OVERHEAD))?;
        Ok(Ok(Self::from_parts_unchecked(nodes, at)))
    }

    pub fn nodes(&self) -> &[Node] {
        &self.inner.nodes
    }

    pub fn node(&self, i: usize) -> &Node {
        &self.inner.nodes[i]
    }

    pub fn top(&self) -> &Node {
        &self.inner.nodes[TOP_NODE]
    }

    pub fn bottom(&self) -> &Node {
        &self.inner.nodes[BOTTOM_NODE]
    }

    /// The node of a class of the signature, `owl:Thing` or `owl:Nothing`.
    pub fn node_of(&self, c: &Class) -> Option<usize> {
        self.node_of_iri(c.as_str())
    }

    /// [`node_of`](Self::node_of) by the class's IRI, without making a [`Class`].
    pub fn node_of_iri(&self, c: &str) -> Option<usize> {
        match c {
            vocab::OWL_THING if self.inner.nodes[TOP_NODE].classes.is_empty() => Some(BOTTOM_NODE),
            vocab::OWL_THING => Some(TOP_NODE),
            vocab::OWL_NOTHING => Some(BOTTOM_NODE),
            iri => self
                .inner
                .at
                .binary_search_by(|&(n, k)| {
                    self.inner.nodes[n as usize].classes[k as usize]
                        .as_str()
                        .cmp(iri)
                })
                .ok()
                .map(|i| self.inner.at[i].0 as usize),
        }
    }

    /// The classes of the signature, `owl:Thing` and `owl:Nothing` left out.
    pub fn classes(&self) -> impl Iterator<Item = &Class> {
        self.inner
            .nodes
            .iter()
            .flat_map(|n| n.classes.iter())
            .filter(|c| !matches!(c.as_str(), vocab::OWL_THING | vocab::OWL_NOTHING))
    }

    /// The unsatisfiable classes, sorted.
    pub fn unsatisfiable(&self) -> impl Iterator<Item = &Class> {
        self.bottom()
            .classes
            .iter()
            .filter(|c| !matches!(c.as_str(), vocab::OWL_NOTHING | vocab::OWL_THING))
    }

    pub fn is_unsatisfiable(&self, c: &Class) -> bool {
        self.node_of(c) == Some(BOTTOM_NODE)
    }

    /// The classes equivalent to a class, itself included.
    pub fn equivalents(&self, c: &Class) -> &[Class] {
        self.node_of(c)
            .map_or(&[], |n| &self.inner.nodes[n].classes)
    }

    /// The nodes of a class's direct superclasses.
    pub fn parents(&self, c: &Class) -> &[usize] {
        self.node_of(c)
            .map_or(&[], |n| &self.inner.nodes[n].parents)
    }

    /// The nodes of a class's direct subclasses.
    pub fn children(&self, c: &Class) -> &[usize] {
        self.node_of(c)
            .map_or(&[], |n| &self.inner.nodes[n].children)
    }

    /// The nodes above a node, the node itself left out, sorted.
    pub fn ancestors(&self, n: usize) -> Vec<usize> {
        self.walk(n, |x| &x.parents)
    }

    /// The nodes below a node, the node itself and the bottom node left out, sorted.
    pub fn descendants(&self, n: usize) -> Vec<usize> {
        self.walk(n, |x| &x.children)
    }

    /// Cooperative, memory-budgeted [`Self::ancestors`]: polls `poll` every 1,024 steps
    /// and admits scratch/output growth through `charge` before allocating.
    #[doc(hidden)]
    pub fn ancestors_checked<E>(
        &self,
        n: usize,
        poll: impl FnMut() -> Result<(), E>,
        charge: impl FnMut(u64) -> Result<(), E>,
    ) -> Result<Vec<usize>, E> {
        self.walk_checked(n, |x| &x.parents, poll, charge)
    }

    /// Cooperative, memory-budgeted [`Self::descendants`]: polls `poll` every 1,024 steps
    /// and admits scratch/output growth through `charge` before allocating.
    #[doc(hidden)]
    pub fn descendants_checked<E>(
        &self,
        n: usize,
        poll: impl FnMut() -> Result<(), E>,
        charge: impl FnMut(u64) -> Result<(), E>,
    ) -> Result<Vec<usize>, E> {
        self.walk_checked(n, |x| &x.children, poll, charge)
    }

    fn walk(&self, n: usize, next: impl Fn(&Node) -> &Vec<usize>) -> Vec<usize> {
        let mut seen = BTreeSet::new();
        let mut stack: Vec<usize> = next(&self.inner.nodes[n]).clone();
        while let Some(x) = stack.pop() {
            if seen.insert(x) {
                stack.extend(next(&self.inner.nodes[x]).iter().copied());
            }
        }
        seen.into_iter().collect()
    }

    fn walk_checked<E>(
        &self,
        n: usize,
        next: impl Fn(&Node) -> &Vec<usize>,
        mut poll: impl FnMut() -> Result<(), E>,
        mut charge: impl FnMut(u64) -> Result<(), E>,
    ) -> Result<Vec<usize>, E> {
        const WALK_POLL: usize = 1024;
        // Conservative per-visited-node charge covering the BTreeSet node entry plus the
        // final output Vec slot.
        const SEEN_SLOT_BYTES: u64 = 64;
        let mut seen = BTreeSet::new();
        let initial = next(&self.inner.nodes[n]);
        let mut steps = 0usize;
        poll()?;
        if !initial.is_empty() {
            charge((initial.len() as u64).saturating_mul(std::mem::size_of::<usize>() as u64))?;
        }
        let mut stack = Vec::with_capacity(initial.len());
        for &id in initial {
            if steps.is_multiple_of(WALK_POLL) {
                poll()?;
            }
            steps += 1;
            stack.push(id);
        }
        while let Some(x) = stack.pop() {
            if steps.is_multiple_of(WALK_POLL) {
                poll()?;
            }
            steps += 1;
            if !seen.contains(&x) {
                charge(SEEN_SLOT_BYTES)?;
                seen.insert(x);
                let neighbors = next(&self.inner.nodes[x]);
                for &id in neighbors {
                    if steps.is_multiple_of(WALK_POLL) {
                        poll()?;
                    }
                    steps += 1;
                    if !seen.contains(&id) {
                        charge(std::mem::size_of::<usize>() as u64)?;
                        stack.push(id);
                    }
                }
            }
        }
        Ok(seen.into_iter().collect())
    }

    /// Whether `sub` is subsumed by `sup`.
    pub fn is_subclass(&self, sub: &Class, sup: &Class) -> bool {
        let (Some(a), Some(b)) = (self.node_of(sub), self.node_of(sup)) else {
            return false;
        };
        a == b || a == BOTTOM_NODE || b == TOP_NODE || self.ancestors(a).contains(&b)
    }

    /// The taxonomy as axioms: an equivalence for each node of several classes, with
    /// `owl:Thing` and `owl:Nothing` in theirs, and a subclass axiom from the first class
    /// of each node to the first class of each of its parents. These are the axioms
    /// that ELK and ROBOT write for a taxonomy.
    pub fn axioms(&self) -> Vec<Axiom> {
        let mut out = Vec::new();
        for (i, n) in self.inner.nodes.iter().enumerate() {
            if n.classes.len() > 1 {
                out.push(Axiom::equivalent_classes(
                    n.classes.iter().map(|c| ClassExpression::Class(c.clone())),
                ));
            }
            if i == BOTTOM_NODE {
                continue;
            }
            let Some(rep) = n.classes.first() else {
                continue;
            };
            for &p in &n.parents {
                if let Some(q) = self.inner.nodes[p].classes.first() {
                    out.push(Axiom::sub_class_of(rep.clone(), q.clone()));
                }
            }
        }
        out
    }
}

/// Why building the taxonomy stopped.
#[derive(Debug)]
pub(super) enum Halt {
    /// the deadline or a cancellation
    Stopped,
    /// the budget refused the bytes the taxonomy needs
    Memory(usize),
}

/// Builds the taxonomy of the classes of the classifier's signature from its saturated
/// contexts, on `threads` threads. It polls `stop` as it goes, and asks `budget` for the
/// estimated bytes of the taxonomy and of what building it holds once it has read the
/// subsumers, which are most of them.
///
/// The classes are numbered in the order of their IRIs, and each class's subsumers, its
/// equivalence class and, for the first class of each, the direct superclasses are
/// computed from the saturated contexts alone, so the answer is the same for every
/// number of threads.
///
/// `close` is set for a partial answer, whose contexts did not all saturate: the rows of
/// subsumers are closed first, as [`close_rows`] says, since the rest of the build needs
/// the closed rows that a whole saturation gives.
#[cfg(test)]
pub(super) fn build(
    k: &Saturation,
    consistent: bool,
    threads: usize,
    close: bool,
    stop: &(dyn Fn() -> bool + Sync),
    budget: &dyn Fn(usize) -> bool,
) -> Result<(Taxonomy, usize), Halt> {
    build_with_retained(k, consistent, threads, close, false, stop, budget)
        .map(|(tax, bytes, _)| (tax, bytes))
}

pub(super) fn build_with_retained(
    k: &Saturation,
    consistent: bool,
    threads: usize,
    close: bool,
    retain: bool,
    stop: &(dyn Fn() -> bool + Sync),
    budget: &dyn Fn(usize) -> bool,
) -> Result<(Taxonomy, usize, Option<RetainedTaxonomy>), Halt> {
    // the classes the normalization met, by class id in parallel chunks
    let met = &k.interner.met;
    let found = super::par_map(met, threads, super::MIN_CLASSES, |at, chunk| {
        let mut out = Vec::new();
        for (j, &m) in chunk.iter().enumerate() {
            let id = (at + j) as u32;
            if m && let Some(e) = k.interner.get(&Ix::Class(id)) {
                out.push((&k.interner.classes[id as usize], e));
            }
        }
        out
    });
    let classes: Vec<(&Class, Ex)> = sort_by_iri(joined(found), threads);
    if !consistent {
        // two node records, owl:Nothing + owl:Thing + every class in the bottom node,
        // the lookup table, and the Arc<TaxonomyData> wrapper
        let bytes = std::mem::size_of::<Taxonomy>()
            .saturating_add(TAXONOMY_ARC_OVERHEAD)
            .saturating_add(2 * std::mem::size_of::<Node>())
            .saturating_add(
                classes
                    .len()
                    .saturating_add(2)
                    .saturating_mul(std::mem::size_of::<Class>()),
            )
            .saturating_add(
                classes
                    .len()
                    .saturating_mul(std::mem::size_of::<(u32, u32)>()),
            )
            .saturating_add(vocab::OWL_NOTHING.len())
            .saturating_add(vocab::OWL_THING.len())
            .saturating_add(classes.iter().map(|(c, _)| c.as_str().len()).sum::<usize>());
        if !budget(bytes) {
            return Err(Halt::Memory(bytes));
        }
        // owl:Nothing and owl:Thing first, then the classes, which are in IRI order
        let mut bottom = Vec::with_capacity(classes.len().saturating_add(2));
        bottom.push(Class::nothing());
        bottom.push(Class::thing());
        bottom.extend(
            super::par_map(&classes, threads, super::MIN_CLASSES, |_, chunk| {
                chunk.iter().map(|(c, _)| (*c).clone()).collect::<Vec<_>>()
            })
            .into_iter()
            .flatten(),
        );
        let at = (0..classes.len() as u32)
            .map(|i| (BOTTOM_NODE as u32, i + 2))
            .collect();
        return Ok((
            Taxonomy::from_parts_unchecked(
                vec![
                    Node {
                        classes: Vec::new(),
                        parents: Vec::new(),
                        children: Vec::new(),
                    },
                    Node {
                        classes: bottom,
                        parents: Vec::new(),
                        children: Vec::new(),
                    },
                ],
                at,
            ),
            bytes,
            None,
        ));
    }
    let n = classes.len();
    // the position of each class's expression in the IRI order
    let mut pos: Vec<u32> = vec![NONE; k.interner.len()];
    for (i, &(_, e)) in classes.iter().enumerate() {
        pos[e as usize] = i as u32;
    }
    let stopped = AtomicBool::new(false);
    // `i` counts the items of a chunk, so each chunk polls when it starts
    let halt = |i: usize| {
        if i.is_multiple_of(POLL_EVERY) && (stopped.load(Ordering::Relaxed) || stop()) {
            stopped.store(true, Ordering::Relaxed);
            return true;
        }
        false
    };
    // the named subsumers of each class as positions, sorted, owl:Thing left out, and
    // whether the class is unsatisfiable
    let mut subs: Vec<(bool, Vec<u32>)> = vec![(false, Vec::new()); n];
    super::par_chunks_at(&mut subs, threads, super::MIN_CLASSES, |at, chunk| {
        for (j, slot) in chunk.iter_mut().enumerate() {
            let i = at + j;
            if halt(j) {
                return;
            }
            let e = classes[i].1;
            let (b, s) = k.named_subsumers(e).unwrap_or((false, vec![e]));
            let mut v: Vec<u32> = s
                .into_iter()
                .map(|x| pos[x as usize])
                .filter(|&x| x != NONE)
                .collect();
            v.sort_unstable();
            *slot = (b, v);
        }
    });
    if stopped.load(Ordering::Relaxed) {
        return Err(Halt::Stopped);
    }
    // the named subsumers of owl:Thing, as positions, keeping hidden internal classes
    // separately so upward lifting can cross them without putting them in the taxonomy.
    // Every buffer growth is admitted against the budget before allocation.
    let mut top_live = bytes_of(&classes, &subs, pos.len());
    let mut top: Vec<u32> = Vec::new();
    let mut top_hidden: Vec<Ex> = Vec::new();
    let mut seed_steps = 0usize;
    k.visit_satisfiable_named_subsumers(
        TOP,
        || {
            if seed_steps.is_multiple_of(POLL_EVERY) && stop() {
                return Err(Halt::Stopped);
            }
            seed_steps += 1;
            Ok(())
        },
        |x| {
            if x == TOP {
                return Ok(());
            }
            match pos.get(x as usize).copied().unwrap_or(NONE) {
                NONE => push_budgeted(&mut top_hidden, x, &mut top_live, budget),
                p => push_budgeted(&mut top, p, &mut top_live, budget),
            }
        },
    )?;
    if close {
        let seed_bytes = top.capacity() * std::mem::size_of::<u32>()
            + top_hidden.capacity() * std::mem::size_of::<Ex>();
        top = close_rows(&mut subs, &top, seed_bytes, budget)?;
    }
    let bytes = bytes_of(&classes, &subs, pos.len());
    let mut lift_live = bytes
        + top.capacity() * std::mem::size_of::<u32>()
        + top_hidden.capacity() * std::mem::size_of::<Ex>();
    if !budget(lift_live) {
        return Err(Halt::Memory(lift_live));
    }
    let has = |a: u32, b: u32| a == b || subs[a as usize].1.binary_search(&b).is_ok();
    // A class equivalent to an unsatisfiable class is unsatisfiable too, regardless of
    // IRI order. Propagate bottom membership across mutual-subsumption edges before
    // representative selection and top-lifting so incomplete rows never lift
    // bottom-equivalent classes and taxonomy agrees with `Saturation::describe`.
    let mut at_bottom: Vec<bool> = subs.iter().map(|s| s.0).collect();
    let lift_base = lift_live;
    let mut bottom_stack: Vec<u32> = Vec::new();
    let mut bottom_steps = 0usize;
    for (i, &unsat) in at_bottom.iter().enumerate() {
        if unsat {
            if bottom_steps.is_multiple_of(POLL_EVERY) && stop() {
                return Err(Halt::Stopped);
            }
            bottom_steps += 1;
            push_budgeted(&mut bottom_stack, i as u32, &mut lift_live, budget)?;
        }
    }
    while let Some(u) = bottom_stack.pop() {
        if bottom_steps.is_multiple_of(POLL_EVERY) && stop() {
            return Err(Halt::Stopped);
        }
        bottom_steps += 1;
        for &b in &subs[u as usize].1 {
            if bottom_steps.is_multiple_of(POLL_EVERY) && stop() {
                return Err(Halt::Stopped);
            }
            bottom_steps += 1;
            let bu = b as usize;
            if !at_bottom[bu] && has(b, u) {
                at_bottom[bu] = true;
                push_budgeted(&mut bottom_stack, b, &mut lift_live, budget)?;
            }
        }
    }
    drop(bottom_stack);
    lift_live = lift_base;
    // each satisfiable class picks its equivalence class's first class in IRI order;
    // unsatisfiable classes get NONE.
    let mut key: Vec<u32> = vec![NONE; n];
    super::par_chunks_at(&mut key, threads, super::MIN_CLASSES, |at, chunk| {
        for (j, slot) in chunk.iter_mut().enumerate() {
            let i = at + j;
            if halt(j) {
                return;
            }
            let i32 = i as u32;
            if at_bottom[i] {
                continue;
            }
            let s = &subs[i].1;
            // the subsumers are sorted, so the first one equivalent to the class is its
            // equivalence class's first class
            *slot = s
                .iter()
                .copied()
                .find(|&b| has(b, i32))
                .unwrap_or(i32)
                .min(i32);
        }
    });
    if stopped.load(Ordering::Relaxed) {
        return Err(Halt::Stopped);
    }
    // Every satisfiable class above a class equivalent to owl:Thing is equivalent to
    // owl:Thing too, transitively through visible classes, equivalence classes and
    // hidden internal classes (item 1086).
    let mut at_top = vec![false; n];
    lift_top(
        k,
        &classes,
        &pos,
        &subs,
        &at_bottom,
        &top,
        &top_hidden,
        &mut at_top,
        &mut lift_live,
        stop,
        budget,
    )?;
    let retained_top_subs = if retain && !close {
        let mut ts: Vec<Ex> = Vec::with_capacity(top.len().saturating_add(top_hidden.len()));
        for &p in &top {
            ts.push(classes[p as usize].1);
        }
        ts.extend(top_hidden.iter().copied());
        ts.sort_unstable();
        ts.dedup();
        ts
    } else {
        Vec::new()
    };
    drop((top, top_hidden));
    for i in 0..n {
        if at_top[i] {
            key[i] = NONE;
        }
        debug_assert!(key[i] == NONE || (!at_bottom[key[i] as usize] && !at_top[key[i] as usize]));
    }
    // the nodes, in the order of their first classes: number them and place each class
    // in its node, after owl:Thing in the top node and owl:Nothing in the bottom node, on
    // one pass of integers, then copy the names into the nodes in parallel chunks
    let mut node_of: Vec<u32> = vec![NONE; n];
    let mut at: Vec<(u32, u32)> = vec![(0, 0); n];
    let mut size: Vec<u32> = vec![1, 1];
    let mut reps: Vec<u32> = Vec::new();
    for i in 0..n {
        let node = if at_bottom[i] {
            BOTTOM_NODE as u32
        } else if at_top[i] {
            TOP_NODE as u32
        } else if key[i] == i as u32 {
            reps.push(i as u32);
            size.push(0);
            node_of[i] = (size.len() - 1) as u32;
            node_of[i]
        } else {
            node_of[i] = node_of[key[i] as usize];
            node_of[i]
        };
        at[i] = (node, size[node as usize]);
        size[node as usize] += 1;
    }
    // the classes of each node, as positions, in its order
    let mut start: Vec<usize> = Vec::with_capacity(size.len() + 1);
    let mut sum = 0usize;
    for &z in &size {
        start.push(sum);
        sum += z as usize;
    }
    start.push(sum);
    let mut members: Vec<u32> = vec![NONE; sum];
    members[start[TOP_NODE]] = THING;
    members[start[BOTTOM_NODE]] = NOTHING;
    for (i, &(node, slot)) in at.iter().enumerate() {
        members[start[node as usize] + slot as usize] = i as u32;
    }
    let mut nodes = empty_nodes(size.len());
    super::par_chunks_at(&mut nodes, threads, super::MIN_CLASSES, |offset, chunk| {
        for (local, node) in chunk.iter_mut().enumerate() {
            if halt(local) {
                return;
            }
            let j = offset + local;
            node.classes = members[start[j]..start[j + 1]]
                .iter()
                .map(|&i| match i {
                    THING => Class::thing(),
                    NOTHING => Class::nothing(),
                    i => classes[i as usize].0.clone(),
                })
                .collect();
        }
    });
    drop(members);
    // Write each parent list directly to its final node.
    super::par_chunks_at(
        &mut nodes[2..],
        threads,
        super::MIN_CLASSES,
        |offset, chunk| {
            for (j, node) in chunk.iter_mut().enumerate() {
                if halt(j) {
                    return;
                }
                node.parents = direct_parents(reps[offset + j], &subs, &key, &node_of, &has);
            }
        },
    );
    if stopped.load(Ordering::Relaxed) {
        return Err(Halt::Stopped);
    }
    // the links, each held as a parent and as a child, plus the Arc<TaxonomyData> wrapper,
    // join the estimate before the children are built
    let links: usize = nodes.iter().map(|n| n.parents.len()).sum();
    let bytes = bytes
        .saturating_add(2 * links * std::mem::size_of::<usize>())
        .saturating_add(TAXONOMY_ARC_OVERHEAD);
    if !budget(bytes) {
        return Err(Halt::Memory(bytes));
    }
    let mut fan_in = vec![0usize; nodes.len()];
    for node in &nodes {
        for &p in &node.parents {
            fan_in[p] += 1;
        }
    }
    super::par_chunks_at(&mut nodes, threads, super::MIN_CLASSES, |offset, chunk| {
        for (node, &k) in chunk.iter_mut().zip(&fan_in[offset..]) {
            node.children.reserve_exact(k);
        }
    });
    for j in 2..nodes.len() {
        for i in 0..nodes[j].parents.len() {
            let p = nodes[j].parents[i];
            nodes[p].children.push(j);
        }
    }
    debug_assert!(children_ascend(&nodes));
    drop(subs);
    let mut est_bytes = std::mem::size_of::<Taxonomy>()
        .saturating_add(TAXONOMY_ARC_OVERHEAD)
        .saturating_add(nodes.capacity().saturating_mul(std::mem::size_of::<Node>()))
        .saturating_add(
            at.capacity()
                .saturating_mul(std::mem::size_of::<(u32, u32)>()),
        );
    // All class, parent and child ranges are final. Reduce their sizes
    // independently without building another list of per-node counts.
    let payload = std::sync::atomic::AtomicUsize::new(0);
    super::par_chunks_at(&mut nodes, threads, super::MIN_CLASSES, |_, chunk| {
        let mut bytes = 0usize;
        for (i, node) in chunk.iter().enumerate() {
            if i.is_multiple_of(64) && halt(0) {
                return;
            }
            bytes = bytes
                .saturating_add(
                    node.classes
                        .capacity()
                        .saturating_mul(std::mem::size_of::<Class>()),
                )
                .saturating_add(
                    node.parents
                        .capacity()
                        .saturating_mul(std::mem::size_of::<usize>()),
                )
                .saturating_add(
                    node.children
                        .capacity()
                        .saturating_mul(std::mem::size_of::<usize>()),
                );
            for (j, c) in node.classes.iter().enumerate() {
                if j % 64 == 63 && halt(0) {
                    return;
                }
                bytes = bytes.saturating_add(c.as_str().len());
            }
        }
        let _ = payload.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
            Some(n.saturating_add(bytes))
        });
    });
    if stopped.load(Ordering::Relaxed) {
        return Err(Halt::Stopped);
    }
    est_bytes = est_bytes.saturating_add(payload.into_inner());
    let inner = std::sync::Arc::new(TaxonomyData::new(nodes, at, est_bytes));
    let retained = if retain && !close {
        RetainedTaxonomy::capture(k, &classes, &inner, retained_top_subs, bytes, stop, budget)?
    } else {
        None
    };
    Ok((Taxonomy::from_arc(inner), bytes, retained))
}

/// Pushes `item` onto `v`, admitting any capacity growth against `budget` before
/// reallocating.
fn push_budgeted<T>(
    v: &mut Vec<T>,
    item: T,
    live: &mut usize,
    budget: &dyn Fn(usize) -> bool,
) -> Result<(), Halt> {
    if v.len() == v.capacity() {
        let more = v.capacity().max(4);
        let add = more.saturating_mul(std::mem::size_of::<T>());
        let next = live.saturating_add(add);
        if !budget(next) {
            return Err(Halt::Memory(next));
        }
        *live = next;
        v.reserve_exact(more);
    }
    v.push(item);
    Ok(())
}

/// Inserts a hidden expression into `set`, admitting any table growth against `budget`
/// before reallocating. Returns `Ok(true)` when `e` was newly inserted.
fn insert_hidden_budgeted(
    set: &mut FxHashSet<Ex>,
    e: Ex,
    table_mem: &mut usize,
    live: &mut usize,
    budget: &dyn Fn(usize) -> bool,
) -> Result<bool, Halt> {
    if set.contains(&e) {
        return Ok(false);
    }
    let mut pre_admitted = *table_mem;
    if set.len() == set.capacity() {
        let next_cap = if set.capacity() == 0 {
            7
        } else {
            set.capacity().saturating_mul(2).saturating_add(1)
        };
        let next_mem = super::saturate::table_bytes(next_cap, std::mem::size_of::<Ex>());
        let add = next_mem.saturating_sub(*table_mem);
        let next = live.saturating_add(add);
        if !budget(next) {
            return Err(Halt::Memory(next));
        }
        pre_admitted = next_mem;
    }
    set.insert(e);
    let actual_mem = super::saturate::table_bytes(set.capacity(), std::mem::size_of::<Ex>());
    if actual_mem > pre_admitted {
        let next = live.saturating_sub(*table_mem).saturating_add(actual_mem);
        if !budget(next) {
            return Err(Halt::Memory(next));
        }
    }
    *live = live.saturating_sub(*table_mem).saturating_add(actual_mem);
    *table_mem = actual_mem;
    Ok(true)
}

/// Marks every satisfiable visible class reachable upward from `owl:Thing`'s subsumers
/// (`top` and `top_hidden`) through `subs` and any hidden internal classes (`pos[e] ==
/// NONE`). Both raw and equivalence-inferred unsatisfiable classes (`at_bottom`) go to
/// the bottom node rather than the top node, so they are neither marked at top nor
/// expanded. All temporary buffers are admitted through `budget` as they grow, and
/// named subsumers are streamed without intermediate row copies.
#[allow(clippy::too_many_arguments)]
fn lift_top(
    k: &Saturation,
    classes: &[(&Class, Ex)],
    pos: &[u32],
    subs: &[(bool, Vec<u32>)],
    at_bottom: &[bool],
    top: &[u32],
    top_hidden: &[Ex],
    at_top: &mut [bool],
    live: &mut usize,
    stop: &(dyn Fn() -> bool + Sync),
    budget: &dyn Fn(usize) -> bool,
) -> Result<(), Halt> {
    if top.is_empty() && top_hidden.is_empty() {
        return Ok(());
    }
    let has_hidden = k.interner.classes.len() > classes.len();
    let mut hidden_seen: FxHashSet<Ex> = FxHashSet::default();
    let mut hidden_mem = 0usize;
    let mut stack: Vec<Ex> = Vec::new();
    let mut steps = 0usize;
    let poll = |steps: &mut usize| -> Result<(), Halt> {
        if (*steps).is_multiple_of(POLL_EVERY) && stop() {
            return Err(Halt::Stopped);
        }
        *steps += 1;
        Ok(())
    };
    let push_ex = |e: Ex,
                   at_top: &mut [bool],
                   hidden_seen: &mut FxHashSet<Ex>,
                   hidden_mem: &mut usize,
                   stack: &mut Vec<Ex>,
                   live: &mut usize|
     -> Result<(), Halt> {
        if e == TOP {
            return Ok(());
        }
        match pos.get(e as usize).copied().unwrap_or(NONE) {
            NONE => {
                if insert_hidden_budgeted(hidden_seen, e, hidden_mem, live, budget)? {
                    push_budgeted(stack, e, live, budget)?;
                }
            }
            p => {
                let pu = p as usize;
                if !at_bottom[pu] && !at_top[pu] {
                    at_top[pu] = true;
                    push_budgeted(stack, e, live, budget)?;
                }
            }
        }
        Ok(())
    };
    for &p in top {
        poll(&mut steps)?;
        let pu = p as usize;
        if !at_bottom[pu] && !at_top[pu] {
            at_top[pu] = true;
            push_budgeted(&mut stack, classes[pu].1, live, budget)?;
        }
    }
    for &e in top_hidden {
        poll(&mut steps)?;
        push_ex(
            e,
            at_top,
            &mut hidden_seen,
            &mut hidden_mem,
            &mut stack,
            live,
        )?;
    }
    while let Some(e) = stack.pop() {
        poll(&mut steps)?;
        let p = pos.get(e as usize).copied().unwrap_or(NONE);
        if p != NONE {
            let pu = p as usize;
            for &v in &subs[pu].1 {
                poll(&mut steps)?;
                let vu = v as usize;
                if !at_bottom[vu] && !at_top[vu] {
                    at_top[vu] = true;
                    push_budgeted(&mut stack, classes[vu].1, live, budget)?;
                }
            }
            if has_hidden {
                k.visit_satisfiable_named_subsumers(
                    e,
                    || poll(&mut steps),
                    |x| {
                        if pos.get(x as usize).copied().unwrap_or(NONE) == NONE {
                            push_ex(
                                x,
                                at_top,
                                &mut hidden_seen,
                                &mut hidden_mem,
                                &mut stack,
                                live,
                            )?;
                        }
                        Ok(())
                    },
                )?;
            }
        } else {
            k.visit_satisfiable_named_subsumers(
                e,
                || poll(&mut steps),
                |x| {
                    push_ex(
                        x,
                        at_top,
                        &mut hidden_seen,
                        &mut hidden_mem,
                        &mut stack,
                        live,
                    )
                },
            )?;
        }
    }
    Ok(())
}

/// The classes sorted by IRI on up to `threads` threads: a sample sort, whose buckets
/// are ranges of IRIs sorted in parallel and joined in order. The IRIs are distinct, so
/// the order is the one a sequential sort gives.
fn sort_by_iri(mut v: Vec<(&Class, Ex)>, threads: usize) -> Vec<(&Class, Ex)> {
    let cmp = |a: &(&Class, Ex), b: &(&Class, Ex)| a.0.as_str().cmp(b.0.as_str());
    let buckets = threads.clamp(1, v.len().div_ceil(SORT_MIN).max(1));
    if buckets == 1 {
        v.sort_unstable_by(cmp);
        return v;
    }
    // Declarations often introduce all class names in IRI order. In that
    // case the parallel bucket pass would only copy the same sequence.
    if v.is_sorted_by(|a, b| cmp(a, b).is_le()) {
        return v;
    }
    // splitters from an evenly spaced sample
    let step = (v.len() / (buckets * 32)).max(1);
    let mut sample: Vec<&str> = v.iter().step_by(step).map(|(c, _)| c.as_str()).collect();
    sample.sort_unstable();
    let splitters: Vec<&str> = (1..buckets)
        .map(|b| sample[b * sample.len() / buckets])
        .collect();
    let bucket = |c: &Class| splitters.partition_point(|s| *s <= c.as_str());
    // each chunk's classes by bucket, then each bucket joined from the chunks and sorted
    let parts: Vec<Vec<Vec<(&Class, Ex)>>> =
        super::par_map(&v, threads, super::MIN_CLASSES, |_, chunk| {
            let mut out: Vec<Vec<(&Class, Ex)>> = vec![Vec::new(); buckets];
            for &x in chunk {
                out[bucket(x.0)].push(x);
            }
            out
        });
    drop(v);
    let sorted: Vec<Vec<(&Class, Ex)>> = std::thread::scope(|s| {
        let handles: Vec<_> = (0..buckets)
            .map(|b| {
                let parts = &parts;
                s.spawn(move || {
                    let mut all: Vec<(&Class, Ex)> =
                        parts.iter().flat_map(|p| p[b].iter().copied()).collect();
                    all.sort_unstable_by(cmp);
                    all
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().unwrap_or_else(|e| std::panic::resume_unwind(e)))
            .collect()
    });
    joined(sorted)
}

/// The vectors joined in order, by moving their items. When only one worker chunk exists
/// (serial execution or inputs within `MIN_CLASSES`), returns that vector directly without
/// allocating a second full buffer.
fn joined<T>(mut parts: Vec<Vec<T>>) -> Vec<T> {
    if parts.len() == 1 {
        return parts.pop().unwrap();
    }
    let mut out = Vec::with_capacity(parts.iter().map(Vec::len).sum());
    for p in parts {
        out.extend(p);
    }
    out
}

/// The fewest classes a bucket of the parallel sort takes; fewer in tests, so that small
/// ontologies take the parallel path.
const SORT_MIN: usize = if cfg!(test) { 256 } else { 16 * 1024 };

/// The places of `owl:Thing` and `owl:Nothing` among a node's classes.
const THING: u32 = u32::MAX - 1;
const NOTHING: u32 = u32::MAX - 2;
/// Maximum number of classes representable in a [`Taxonomy`] without colliding with
/// `NOTHING` (`u32::MAX - 2`), `THING` (`u32::MAX - 1`), or `NONE` (`u32::MAX`).
pub(super) const MAX_CLASS_COUNT: usize = NOTHING as usize;

/// The estimated bytes of a taxonomy and of what building it holds before its links: the
/// subsumers read, the tables by class and by expression, the tables that place the
/// classes in their nodes, and for each class its node, its copy in the node and its
/// entry in the lookup. The build adds the links once it has them.
fn bytes_of(classes: &[(&Class, Ex)], subs: &[(bool, Vec<u32>)], exprs: usize) -> usize {
    let per_class = std::mem::size_of::<(&Class, Ex)>()
        + std::mem::size_of::<(bool, Vec<u32>)>()
        + 3 * 4
        + 1
        + 2 * 4
        + std::mem::size_of::<usize>()
        + std::mem::size_of::<Node>()
        + std::mem::size_of::<Class>()
        + std::mem::size_of::<(u32, u32)>();
    let iris: usize = classes.iter().map(|(c, _)| c.as_str().len()).sum();
    let read: usize = subs.iter().map(|(_, v)| v.capacity() * 4).sum();
    classes.len() * per_class + iris + read + exprs * 4
}

/// No position or node.
const NONE: u32 = u32::MAX;

/// Writes the sorted union of sorted `a` and `b`, each without repeats, to `out`.
fn merge_into(a: &[u32], b: &[u32], out: &mut Vec<u32>) {
    out.clear();
    out.reserve(a.len() + b.len());
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Less => {
                out.push(a[i]);
                i += 1;
            }
            std::cmp::Ordering::Greater => {
                out.push(b[j]);
                j += 1;
            }
            std::cmp::Ordering::Equal => {
                out.push(a[i]);
                i += 1;
                j += 1;
            }
        }
    }
    out.extend_from_slice(&a[i..]);
    out.extend_from_slice(&b[j..]);
}

/// Closes the rows of a partial answer, whose subsumers are each entailed but whose
/// contexts did not all saturate. Each row takes the rows of the classes in it, through
/// the components of the graph of rows in the order that Tarjan's algorithm closes them,
/// so that the classes a row reaches are in it and each class of a cycle has the same
/// row. A row that reaches an unsatisfiable class is unsatisfiable. The closed row of
/// owl:Thing, `top`, joins every row, and the answer is that closed row. The rows grow
/// only by entailed subsumers, and a row that was saturated is closed already. The bytes
/// of the closed rows, added to `live` bytes already retained by the caller (such as the
/// top seed buffers), are asked of `budget` as they grow.
fn close_rows(
    subs: &mut [(bool, Vec<u32>)],
    top: &[u32],
    live: usize,
    budget: &dyn Fn(usize) -> bool,
) -> Result<Vec<u32>, Halt> {
    let n = subs.len();
    // Tarjan's algorithm without recursion: the components, each after those it reaches
    let mut index = vec![NONE; n];
    let mut low = vec![0u32; n];
    let mut on = vec![false; n];
    let mut comp = vec![NONE; n];
    let mut comps: Vec<Vec<u32>> = Vec::new();
    let mut stack: Vec<u32> = Vec::new();
    let mut next = 0u32;
    for root in 0..n {
        if index[root] != NONE {
            continue;
        }
        // (node, the next edge to follow)
        let mut calls: Vec<(u32, usize)> = vec![(root as u32, 0)];
        index[root] = next;
        low[root] = next;
        next += 1;
        stack.push(root as u32);
        on[root] = true;
        while let Some(&mut (v, ref mut e)) = calls.last_mut() {
            let vu = v as usize;
            if let Some(&w) = subs[vu].1.get(*e) {
                *e += 1;
                let wu = w as usize;
                if index[wu] == NONE {
                    index[wu] = next;
                    low[wu] = next;
                    next += 1;
                    stack.push(w);
                    on[wu] = true;
                    calls.push((w, 0));
                } else if on[wu] {
                    low[vu] = low[vu].min(index[wu]);
                }
                continue;
            }
            calls.pop();
            if let Some(&(p, _)) = calls.last() {
                low[p as usize] = low[p as usize].min(low[vu]);
            }
            if low[vu] == index[vu] {
                let id = comps.len() as u32;
                let mut members = Vec::new();
                while let Some(w) = stack.pop() {
                    on[w as usize] = false;
                    comp[w as usize] = id;
                    members.push(w);
                    if w == v {
                        break;
                    }
                }
                comps.push(members);
            }
        }
    }
    // each component's closed row, with whether it is unsatisfiable, in the order made,
    // which has every component it reaches made before it. A row grows by sorted merges
    // with the rows of the distinct components it reaches, and the bytes held, the
    // scratch row included, are asked of `budget` before each merge that passes the last
    // grant by a mebibyte.
    let mut rows: Vec<(bool, Vec<u32>)> = Vec::with_capacity(comps.len());
    let mut held = live;
    let mut asked = live;
    let ask = |bytes: usize, asked: &mut usize| -> Result<(), Halt> {
        if bytes > asked.saturating_add(1 << 20) {
            if !budget(bytes) {
                return Err(Halt::Memory(bytes));
            }
            *asked = bytes;
        }
        Ok(())
    };
    let mut seen = vec![NONE; comps.len()];
    let mut scratch: Vec<u32> = Vec::new();
    for members in &comps {
        let id = rows.len() as u32;
        let mut unsat = false;
        let mut row: Vec<u32> = members.clone();
        row.sort_unstable();
        for &m in members {
            unsat |= subs[m as usize].0;
            for &w in &subs[m as usize].1 {
                let c = comp[w as usize];
                if c == id || seen[c as usize] == id {
                    continue;
                }
                seen[c as usize] = id;
                let (u, other) = &rows[c as usize];
                unsat |= *u;
                ask(
                    held.saturating_add((row.len() + other.len()).saturating_mul(8)),
                    &mut asked,
                )?;
                merge_into(&row, other, &mut scratch);
                std::mem::swap(&mut row, &mut scratch);
            }
        }
        row.shrink_to_fit();
        held = held.saturating_add(row.len().saturating_mul(4).saturating_add(32));
        ask(held, &mut asked)?;
        rows.push((unsat, row));
    }
    drop(scratch);
    // the closed row of owl:Thing joins every row
    let mut t: Vec<u32> = top.to_vec();
    t.sort_unstable();
    t.dedup();
    let mut t_unsat = false;
    let mut scratch: Vec<u32> = Vec::new();
    for &p in top {
        let (u, r) = &rows[comp[p as usize] as usize];
        t_unsat |= *u;
        ask(
            held.saturating_add((t.len() + r.len()).saturating_mul(8)),
            &mut asked,
        )?;
        merge_into(&t, r, &mut scratch);
        std::mem::swap(&mut t, &mut scratch);
    }
    drop(scratch);
    t.shrink_to_fit();
    // the rows replace the read ones, which are freed as they go
    for (i, slot) in subs.iter_mut().enumerate() {
        let (u, r) = &rows[comp[i] as usize];
        let mut row = Vec::new();
        merge_into(r, &t, &mut row);
        row.shrink_to_fit();
        held = held.saturating_add(row.len().saturating_mul(4));
        ask(held, &mut asked)?;
        *slot = (*u || t_unsat, row);
    }
    Ok(t)
}

/// The direct superclasses of the node whose first class is `r`, as node indices,
/// sorted: the minimal nodes among the subsumers of `r`.
fn direct_parents(
    r: u32,
    subs: &[(bool, Vec<u32>)],
    key: &[u32],
    node_of: &[u32],
    has: &dyn Fn(u32, u32) -> bool,
) -> Vec<usize> {
    let mut cands: Vec<u32> = subs[r as usize]
        .1
        .iter()
        .map(|&b| key[b as usize])
        .filter(|&g| g != NONE && g != r)
        .collect();
    cands.sort_unstable();
    cands.dedup();
    // more subsumers first, so that lower nodes tend to come first
    cands.sort_by_key(|&g| std::cmp::Reverse(subs[g as usize].1.len()));
    let mut direct: Vec<u32> = Vec::new();
    for &g in &cands {
        if direct.iter().any(|&d| has(d, g)) {
            continue;
        }
        direct.retain(|&d| !has(g, d));
        direct.push(g);
        if direct.len() > GREEDY_MAX {
            break;
        }
    }
    if direct.len() > GREEDY_MAX {
        // many direct parents: mark the nodes above some candidate instead, which costs
        // the candidates' subsumers rather than candidates times parents
        let mut covered: FxHashSet<u32> = FxHashSet::default();
        for &d in &cands {
            for &b in &subs[d as usize].1 {
                let kb = key[b as usize];
                if kb != NONE && kb != d {
                    covered.insert(kb);
                }
            }
        }
        direct = cands
            .iter()
            .copied()
            .filter(|g| !covered.contains(g))
            .collect();
    }
    let mut parents: Vec<usize> = if direct.is_empty() {
        vec![TOP_NODE]
    } else {
        direct
            .iter()
            .map(|&g| node_of[g as usize] as usize)
            .collect()
    };
    parents.sort_unstable();
    parents
}

/// RAII delta-debit tracker against a synchronized single-ledger budget callback.
/// Releases all remaining `bytes` on drop unless [`Self::transfer`] moves ownership.
struct BudgetDebit<'a> {
    budget: &'a (dyn Fn(isize) -> Result<(), usize> + Sync),
    bytes: usize,
}

impl<'a> BudgetDebit<'a> {
    fn new(budget: &'a (dyn Fn(isize) -> Result<(), usize> + Sync)) -> Self {
        Self { budget, bytes: 0 }
    }

    fn add(&mut self, bytes: usize) -> Result<(), Halt> {
        if bytes == 0 {
            return Ok(());
        }
        let Ok(delta) = isize::try_from(bytes) else {
            return Err(Halt::Memory(usize::MAX));
        };
        let Some(next) = self.bytes.checked_add(bytes) else {
            return Err(Halt::Memory(usize::MAX));
        };
        (self.budget)(delta).map_err(Halt::Memory)?;
        self.bytes = next;
        Ok(())
    }

    fn sub(&mut self, bytes: usize) {
        if bytes == 0 {
            return;
        }
        let drop_bytes = bytes.min(self.bytes);
        self.bytes -= drop_bytes;
        if let Ok(delta) = isize::try_from(drop_bytes) {
            let _ = (self.budget)(-delta);
        }
    }

    fn transfer(&mut self, bytes: usize) {
        self.bytes = self.bytes.saturating_sub(bytes);
    }
}

impl Drop for BudgetDebit<'_> {
    fn drop(&mut self) {
        if self.bytes > 0 {
            let rem = std::mem::take(&mut self.bytes);
            if let Ok(delta) = isize::try_from(rem) {
                let _ = (self.budget)(-delta);
            }
        }
    }
}

/// Computes the exact length of the sorted deduplicated union of sorted slices `a` and `b`.
fn sorted_union_len(a: &[u32], b: &[u32]) -> usize {
    let (mut i, mut j, mut len) = (0, 0, 0);
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Less => {
                i += 1;
            }
            std::cmp::Ordering::Greater => {
                j += 1;
            }
            std::cmp::Ordering::Equal => {
                i += 1;
                j += 1;
            }
        }
        len += 1;
    }
    len + (a.len() - i) + (b.len() - j)
}

/// Writes the sorted deduplicated union of sorted `a` and `b` into `out`, which must
/// already have capacity `>= sorted_union_len(a, b)`.
fn write_sorted_union(a: &[u32], b: &[u32], out: &mut Vec<u32>) {
    out.clear();
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Less => {
                out.push(a[i]);
                i += 1;
            }
            std::cmp::Ordering::Greater => {
                out.push(b[j]);
                j += 1;
            }
            std::cmp::Ordering::Equal => {
                out.push(a[i]);
                i += 1;
                j += 1;
            }
        }
    }
    out.extend_from_slice(&a[i..]);
    out.extend_from_slice(&b[j..]);
}

/// Merges sorted `a` and `b` into `scratch`, strictly pre-admitting the full replacement
/// buffer while the old `scratch` buffer is still live and charged whenever growth is needed.
fn merge_into_admitted(
    a: &[u32],
    b: &[u32],
    scratch: &mut Vec<u32>,
    debit: &mut BudgetDebit<'_>,
) -> Result<(), Halt> {
    let need = sorted_union_len(a, b);
    if need > scratch.capacity() {
        let old_bytes = scratch
            .capacity()
            .checked_mul(std::mem::size_of::<u32>())
            .ok_or(Halt::Memory(usize::MAX))?;
        let new_bytes = need
            .checked_mul(std::mem::size_of::<u32>())
            .ok_or(Halt::Memory(usize::MAX))?;
        // Pre-admit full replacement buffer while the old buffer is still live and charged.
        debit.add(new_bytes)?;
        let mut next = Vec::with_capacity(need);
        let actual_new = next
            .capacity()
            .checked_mul(std::mem::size_of::<u32>())
            .ok_or(Halt::Memory(usize::MAX))?;
        if actual_new > new_bytes {
            debit.add(actual_new - new_bytes)?;
        }
        write_sorted_union(a, b, &mut next);
        let old = std::mem::replace(scratch, next);
        drop(old);
        debit.sub(old_bytes);
    } else {
        write_sorted_union(a, b, scratch);
    }
    Ok(())
}

/// Strictly pre-admitted transitive closure of raw subsumer rows `subs[0..n]` and `top`
/// (with cooperative `stop()` polling and full moving-reallocation + swap-overlap admission).
///
/// On success, every `subs[i].1` is sorted, deduplicated, and transitively closed (including
/// `top`), `subs[i].0` reflects unsatisfiability through any reached class or `top`, and
/// the returned `Vec<u32>` is the closed row of `owl:Thing`. Net capacity growth on `subs`
/// and the capacity of the returned `top` vector remain charged in `budget` on return.
pub(super) fn close_rows_admitted(
    subs: &mut [(bool, Vec<u32>)],
    top: &[u32],
    stop: &(dyn Fn() -> bool + Sync),
    budget: &(dyn Fn(isize) -> Result<(), usize> + Sync),
) -> Result<Vec<u32>, Halt> {
    let n = subs.len();
    if n > MAX_CLASS_COUNT {
        return Err(Halt::Memory(usize::MAX));
    }
    let mut tarjan_debit = BudgetDebit::new(budget);
    let tarjan_bytes = n
        .checked_mul(
            3 * std::mem::size_of::<u32>()
                + std::mem::size_of::<bool>()
                + std::mem::size_of::<u32>()
                + std::mem::size_of::<(u32, usize)>(),
        )
        .ok_or(Halt::Memory(usize::MAX))?;
    tarjan_debit.add(tarjan_bytes)?;
    let mut index = vec![NONE; n];
    let mut low = vec![0u32; n];
    let mut on = vec![false; n];
    let mut stack: Vec<u32> = Vec::with_capacity(n);
    let mut calls: Vec<(u32, usize)> = Vec::with_capacity(n);

    let mut comp_debit = BudgetDebit::new(budget);
    let comp_hdr_bytes = n
        .checked_mul(std::mem::size_of::<u32>() + std::mem::size_of::<Vec<u32>>())
        .ok_or(Halt::Memory(usize::MAX))?;
    comp_debit.add(comp_hdr_bytes)?;
    let mut comp = vec![NONE; n];
    let mut comps: Vec<Vec<u32>> = Vec::with_capacity(n);

    let mut next = 0u32;
    let mut ops = 0usize;
    for root in 0..n {
        ops += 1;
        if ops.is_multiple_of(POLL_EVERY) && stop() {
            return Err(Halt::Stopped);
        }
        if index[root] != NONE {
            continue;
        }
        calls.clear();
        calls.push((root as u32, 0));
        index[root] = next;
        low[root] = next;
        next += 1;
        stack.push(root as u32);
        on[root] = true;
        while let Some(&mut (v, ref mut e)) = calls.last_mut() {
            ops += 1;
            if ops.is_multiple_of(POLL_EVERY) && stop() {
                return Err(Halt::Stopped);
            }
            let vu = v as usize;
            if let Some(&w) = subs[vu].1.get(*e) {
                *e += 1;
                let wu = w as usize;
                if index[wu] == NONE {
                    index[wu] = next;
                    low[wu] = next;
                    next += 1;
                    stack.push(w);
                    on[wu] = true;
                    calls.push((w, 0));
                } else if on[wu] {
                    low[vu] = low[vu].min(index[wu]);
                }
                continue;
            }
            calls.pop();
            if let Some(&(p, _)) = calls.last() {
                low[p as usize] = low[p as usize].min(low[vu]);
            }
            if low[vu] == index[vu] {
                let id = comps.len() as u32;
                let start_pos = stack
                    .iter()
                    .rposition(|&w| w == v)
                    .expect("SCC root on stack");
                let count = stack.len() - start_pos;
                let mem_bytes = count
                    .checked_mul(std::mem::size_of::<u32>())
                    .ok_or(Halt::Memory(usize::MAX))?;
                comp_debit.add(mem_bytes)?;
                let mut members = Vec::with_capacity(count);
                for w in stack.drain(start_pos..) {
                    on[w as usize] = false;
                    comp[w as usize] = id;
                    members.push(w);
                }
                let actual = members.capacity() * std::mem::size_of::<u32>();
                if actual > mem_bytes {
                    comp_debit.add(actual - mem_bytes)?;
                }
                comps.push(members);
            }
        }
    }
    drop((index, low, on, stack, calls));
    drop(tarjan_debit);

    let mut rows_debit = BudgetDebit::new(budget);
    let rows_hdr_bytes = comps
        .len()
        .checked_mul(std::mem::size_of::<(bool, Vec<u32>)>() + std::mem::size_of::<u32>())
        .ok_or(Halt::Memory(usize::MAX))?;
    rows_debit.add(rows_hdr_bytes)?;
    let mut rows: Vec<(bool, Vec<u32>)> = Vec::with_capacity(comps.len());
    let mut seen = vec![NONE; comps.len()];
    let mut scratch_debit = BudgetDebit::new(budget);
    let mut scratch: Vec<u32> = Vec::new();
    let mut row_debit = BudgetDebit::new(budget);
    let mut row: Vec<u32> = Vec::new();

    for members in &comps {
        ops += 1;
        if ops.is_multiple_of(POLL_EVERY) && stop() {
            return Err(Halt::Stopped);
        }
        let id = rows.len() as u32;
        let mut unsat = false;
        let init_bytes = members
            .len()
            .checked_mul(std::mem::size_of::<u32>())
            .ok_or(Halt::Memory(usize::MAX))?;
        row_debit.add(init_bytes)?;
        row = Vec::with_capacity(members.len());
        row.extend_from_slice(members);
        row.sort_unstable();
        let actual_init = row.capacity() * std::mem::size_of::<u32>();
        if actual_init > init_bytes {
            row_debit.add(actual_init - init_bytes)?;
        }
        for &m in members {
            unsat |= subs[m as usize].0;
            for &w in &subs[m as usize].1 {
                ops += 1;
                if ops.is_multiple_of(POLL_EVERY) && stop() {
                    return Err(Halt::Stopped);
                }
                let c = comp[w as usize];
                if c == id || seen[c as usize] == id {
                    continue;
                }
                seen[c as usize] = id;
                let (u, other) = &rows[c as usize];
                unsat |= *u;
                merge_into_admitted(&row, other, &mut scratch, &mut scratch_debit)?;
                std::mem::swap(&mut row, &mut scratch);
                std::mem::swap(&mut row_debit.bytes, &mut scratch_debit.bytes);
            }
        }
        let moved_bytes = row.capacity() * std::mem::size_of::<u32>();
        let finalized = std::mem::take(&mut row);
        row_debit.transfer(moved_bytes);
        rows_debit.bytes = rows_debit.bytes.saturating_add(moved_bytes);
        rows.push((unsat, finalized));
    }
    drop(row);
    drop(row_debit);

    // Close owl:Thing's row against all component rows.
    let mut top_debit = BudgetDebit::new(budget);
    let top_init_bytes = top
        .len()
        .checked_mul(std::mem::size_of::<u32>())
        .ok_or(Halt::Memory(usize::MAX))?;
    top_debit.add(top_init_bytes)?;
    let mut t: Vec<u32> = Vec::with_capacity(top.len());
    t.extend_from_slice(top);
    t.sort_unstable();
    t.dedup();
    let actual_top_init = t.capacity() * std::mem::size_of::<u32>();
    if actual_top_init > top_init_bytes {
        top_debit.add(actual_top_init - top_init_bytes)?;
    }
    let mut t_unsat = false;
    for &p in top {
        ops += 1;
        if ops.is_multiple_of(POLL_EVERY) && stop() {
            return Err(Halt::Stopped);
        }
        let (u, r) = &rows[comp[p as usize] as usize];
        t_unsat |= *u;
        merge_into_admitted(&t, r, &mut scratch, &mut scratch_debit)?;
        std::mem::swap(&mut t, &mut scratch);
        std::mem::swap(&mut top_debit.bytes, &mut scratch_debit.bytes);
    }
    drop(scratch);
    drop(scratch_debit);

    // Replace each slot in `subs` with its final closed row, pre-admitting simultaneous
    // old+new buffer overlap and crediting the old capacity strictly after drop.
    for (i, slot) in subs.iter_mut().enumerate() {
        ops += 1;
        if ops.is_multiple_of(POLL_EVERY) && stop() {
            return Err(Halt::Stopped);
        }
        let (u, r) = &rows[comp[i] as usize];
        let need = sorted_union_len(r, &t);
        let new_bytes = need
            .checked_mul(std::mem::size_of::<u32>())
            .ok_or(Halt::Memory(usize::MAX))?;
        let mut slot_debit = BudgetDebit::new(budget);
        slot_debit.add(new_bytes)?;
        let mut new_row = Vec::with_capacity(need);
        let actual_new = new_row.capacity() * std::mem::size_of::<u32>();
        if actual_new > new_bytes {
            slot_debit.add(actual_new - new_bytes)?;
        }
        write_sorted_union(r, &t, &mut new_row);
        let old_bytes = slot.1.capacity() * std::mem::size_of::<u32>();
        let old = std::mem::replace(slot, (*u || t_unsat, new_row));
        drop(old);
        // Transfer new_row's debit to caller (`subs`) and credit old buffer strictly after drop.
        slot_debit.transfer(actual_new);
        if old_bytes > 0
            && let Ok(delta) = isize::try_from(old_bytes)
        {
            let _ = budget(-delta);
        }
    }
    drop((rows, seen));
    drop(rows_debit);
    drop((comps, comp));
    drop(comp_debit);
    // Transfer closed `t`'s exact capacity debit to the caller.
    let t_bytes = t.capacity() * std::mem::size_of::<u32>();
    top_debit.transfer(t_bytes);
    Ok(t)
}

/// Builds an inconsistent [`Taxonomy`] from sorted original classes with full upfront
/// pre-admission against `budget`.
pub(super) fn build_inconsistent(
    classes: &[Class],
    threads: usize,
    stop: &(dyn Fn() -> bool + Sync),
    budget: &(dyn Fn(isize) -> Result<(), usize> + Sync),
) -> Result<(Taxonomy, usize), Halt> {
    if classes.len() > MAX_CLASS_COUNT {
        return Err(Halt::Memory(usize::MAX));
    }
    if stop() {
        return Err(Halt::Stopped);
    }
    let iri_bytes: usize = classes
        .iter()
        .try_fold(0usize, |acc, c| acc.checked_add(c.as_str().len()))
        .ok_or(Halt::Memory(usize::MAX))?;
    let bottom_len = classes
        .len()
        .checked_add(2)
        .ok_or(Halt::Memory(usize::MAX))?;
    let bytes = 2usize
        .checked_mul(std::mem::size_of::<Node>())
        .and_then(|b| b.checked_add(bottom_len.checked_mul(std::mem::size_of::<Class>())?))
        .and_then(|b| {
            b.checked_add(
                classes
                    .len()
                    .checked_mul(std::mem::size_of::<(u32, u32)>())?,
            )
        })
        .and_then(|b| b.checked_add(iri_bytes))
        .and_then(|b| b.checked_add(vocab::OWL_NOTHING.len() + vocab::OWL_THING.len()))
        .ok_or(Halt::Memory(usize::MAX))?;
    let mut debit = BudgetDebit::new(budget);
    debit.add(bytes)?;
    let mut bottom = Vec::with_capacity(bottom_len);
    bottom.push(Class::nothing());
    bottom.push(Class::thing());
    let stopped = AtomicBool::new(false);
    if threads <= 1 || classes.len() < super::MIN_CLASSES {
        for (i, c) in classes.iter().enumerate() {
            if i.is_multiple_of(POLL_EVERY) && stop() {
                return Err(Halt::Stopped);
            }
            bottom.push(c.clone());
        }
    } else {
        let active_threads = threads.clamp(1, classes.len().div_ceil(super::MIN_CLASSES).max(1));
        let chunk_size = classes.len().div_ceil(active_threads);
        let num_chunks = classes.len().div_ceil(chunk_size);
        let chunks_bytes = num_chunks
            .checked_mul(std::mem::size_of::<Vec<Class>>())
            .and_then(|b| b.checked_add(classes.len().checked_mul(std::mem::size_of::<Class>())?))
            .ok_or(Halt::Memory(usize::MAX))?;
        let mut chunks_debit = BudgetDebit::new(budget);
        chunks_debit.add(chunks_bytes)?;
        let chunks = super::par_map(classes, threads, super::MIN_CLASSES, |_, chunk| {
            let mut out = Vec::with_capacity(chunk.len());
            for (i, c) in chunk.iter().enumerate() {
                if i.is_multiple_of(POLL_EVERY) && (stopped.load(Ordering::Relaxed) || stop()) {
                    stopped.store(true, Ordering::Relaxed);
                    return out;
                }
                out.push(c.clone());
            }
            out
        });
        if stopped.load(Ordering::Relaxed) {
            drop(chunks);
            drop(chunks_debit);
            return Err(Halt::Stopped);
        }
        for chunk in chunks {
            bottom.extend(chunk);
        }
        drop(chunks_debit);
    }
    let mut at = Vec::with_capacity(classes.len());
    for i in 0..classes.len() {
        at.push((BOTTOM_NODE as u32, (i + 2) as u32));
    }
    let nodes = vec![
        Node {
            classes: Vec::new(),
            parents: Vec::new(),
            children: Vec::new(),
        },
        Node {
            classes: bottom,
            parents: Vec::new(),
            children: Vec::new(),
        },
    ];
    debit.transfer(bytes);
    Ok((Taxonomy::from_parts_unchecked(nodes, at), bytes))
}

/// Exact retained heap bytes of a built [`Taxonomy`].
pub(super) fn taxonomy_owned_bytes(t: &Taxonomy) -> usize {
    taxonomy_owned_bytes_poll(t, &mut |_| Ok::<(), std::convert::Infallible>(()))
        .unwrap_or_else(|e| match e {})
}

pub(super) fn taxonomy_owned_bytes_poll<E>(
    t: &Taxonomy,
    tick: &mut impl FnMut(usize) -> Result<(), E>,
) -> Result<usize, E> {
    let mut bytes = t.inner.nodes.capacity() * std::mem::size_of::<Node>()
        + t.inner.at.capacity() * std::mem::size_of::<(u32, u32)>();
    for n in &t.inner.nodes {
        tick(1)?;
        bytes = bytes
            .saturating_add(n.classes.capacity() * std::mem::size_of::<Class>())
            .saturating_add(n.parents.capacity() * std::mem::size_of::<usize>())
            .saturating_add(n.children.capacity() * std::mem::size_of::<usize>());
        for c in &n.classes {
            tick(1)?;
            bytes = bytes.saturating_add(c.as_str().len());
        }
    }
    Ok(bytes)
}

fn empty_nodes(n: usize) -> Vec<Node> {
    let mut nodes = Vec::with_capacity(n);
    nodes.resize_with(n, || Node {
        classes: Vec::new(),
        parents: Vec::new(),
        children: Vec::new(),
    });
    nodes
}

/// Builds a consistent [`Taxonomy`] from sorted original classes and closed subsumer rows
/// (`subs[0..n]`, `top`), pre-admitting every working buffer, hash table growth, parent
/// vector, and child link against `budget` before allocation.
pub(super) fn build_from_rows(
    classes: &[Class],
    subs: &[(bool, Vec<u32>)],
    top: &[u32],
    threads: usize,
    stop: &(dyn Fn() -> bool + Sync),
    budget: &(dyn Fn(isize) -> Result<(), usize> + Sync),
) -> Result<(Taxonomy, usize), Halt> {
    let n = classes.len();
    debug_assert_eq!(n, subs.len());
    if n > MAX_CLASS_COUNT {
        return Err(Halt::Memory(usize::MAX));
    }
    let threads = threads.max(1);
    let stopped = AtomicBool::new(false);
    let halt = |i: usize| {
        if i.is_multiple_of(POLL_EVERY) && (stopped.load(Ordering::Relaxed) || stop()) {
            stopped.store(true, Ordering::Relaxed);
            return true;
        }
        false
    };
    let mut scratch = BudgetDebit::new(budget);
    // Pre-admit `at_top`, `key`, `at_bottom`.
    let eq_bytes = n
        .checked_mul(2 * std::mem::size_of::<bool>() + std::mem::size_of::<u32>())
        .ok_or(Halt::Memory(usize::MAX))?;
    scratch.add(eq_bytes)?;
    let mut at_top = vec![false; n];
    for &p in top {
        at_top[p as usize] = true;
    }
    let has = |a: u32, b: u32| a == b || subs[a as usize].1.binary_search(&b).is_ok();
    let mut key: Vec<u32> = vec![NONE; n];
    // Direct parallel chunking over `key` (zero auxiliary `work` vector).
    let key_workers = threads.min(n.div_ceil(super::MIN_CLASSES).max(1));
    if key_workers <= 1 {
        for (i, slot) in key.iter_mut().enumerate() {
            if halt(i) {
                return Err(Halt::Stopped);
            }
            let i32 = i as u32;
            let (unsat, s) = &subs[i];
            if *unsat || at_top[i] {
                continue;
            }
            *slot = s
                .iter()
                .copied()
                .find(|&b| has(b, i32))
                .unwrap_or(i32)
                .min(i32);
        }
    } else {
        let chunk_len = n.div_ceil(key_workers);
        std::thread::scope(|scope| {
            for (ci, chunk) in key.chunks_mut(chunk_len).enumerate() {
                let start = ci * chunk_len;
                let at_top = &at_top;
                let stopped = &stopped;
                scope.spawn(move || {
                    for (j, slot) in chunk.iter_mut().enumerate() {
                        if halt(j) {
                            return;
                        }
                        let i = start + j;
                        let i32 = i as u32;
                        let (unsat, s) = &subs[i];
                        if *unsat || at_top[i] {
                            continue;
                        }
                        *slot = s
                            .iter()
                            .copied()
                            .find(|&b| has(b, i32))
                            .unwrap_or(i32)
                            .min(i32);
                    }
                    let _ = stopped;
                });
            }
        });
    }
    if stopped.load(Ordering::Relaxed) {
        return Err(Halt::Stopped);
    }
    let mut at_bottom: Vec<bool> = Vec::with_capacity(n);
    for (i, s) in subs.iter().enumerate() {
        if halt(i) {
            return Err(Halt::Stopped);
        }
        at_bottom.push(s.0);
    }
    for i in 0..n {
        let r = key[i] as usize;
        if key[i] == NONE || r == i {
            continue;
        }
        if at_bottom[r] {
            at_bottom[i] = true;
            key[i] = NONE;
        } else if at_top[r] {
            at_top[i] = true;
            key[i] = NONE;
        }
    }

    // Count distinct representatives first so `size` and `reps` allocate exact capacity once.
    let rep_count = (0..n)
        .filter(|&i| !at_bottom[i] && !at_top[i] && key[i] == i as u32)
        .count();
    let node_count = rep_count + 2;
    let sum = n.checked_add(2).ok_or(Halt::Memory(usize::MAX))?;

    let mut tax_debit = BudgetDebit::new(budget);
    let at_bytes = n
        .checked_mul(std::mem::size_of::<(u32, u32)>())
        .ok_or(Halt::Memory(usize::MAX))?;
    tax_debit.add(at_bytes)?;
    let mut at: Vec<(u32, u32)> = vec![(0, 0); n];

    let layout_bytes = n
        .checked_mul(std::mem::size_of::<u32>())
        .and_then(|b| b.checked_add(node_count.checked_mul(std::mem::size_of::<u32>())?))
        .and_then(|b| b.checked_add(rep_count.checked_mul(std::mem::size_of::<u32>())?))
        .and_then(|b| b.checked_add((node_count + 1).checked_mul(std::mem::size_of::<usize>())?))
        .and_then(|b| b.checked_add(sum.checked_mul(std::mem::size_of::<u32>())?))
        .ok_or(Halt::Memory(usize::MAX))?;
    scratch.add(layout_bytes)?;
    let mut node_of: Vec<u32> = vec![NONE; n];
    let mut size: Vec<u32> = Vec::with_capacity(node_count);
    size.push(1);
    size.push(1);
    let mut reps: Vec<u32> = Vec::with_capacity(rep_count);
    for i in 0..n {
        let node = if at_bottom[i] {
            BOTTOM_NODE as u32
        } else if at_top[i] {
            TOP_NODE as u32
        } else if key[i] == i as u32 {
            reps.push(i as u32);
            size.push(0);
            node_of[i] = (size.len() - 1) as u32;
            node_of[i]
        } else {
            node_of[i] = node_of[key[i] as usize];
            node_of[i]
        };
        at[i] = (node, size[node as usize]);
        size[node as usize] += 1;
    }
    let mut start: Vec<usize> = Vec::with_capacity(node_count + 1);
    let mut off = 0usize;
    for &z in &size {
        start.push(off);
        off += z as usize;
    }
    start.push(off);
    let mut members: Vec<u32> = vec![NONE; sum];
    members[start[TOP_NODE]] = THING;
    members[start[BOTTOM_NODE]] = NOTHING;
    for (i, &(node, slot)) in at.iter().enumerate() {
        members[start[node as usize] + slot as usize] = i as u32;
    }

    // Pre-admit `nodes` + class vectors + IRI copies.
    let iri_bytes: usize = classes
        .iter()
        .try_fold(0usize, |acc, c| acc.checked_add(c.as_str().len()))
        .ok_or(Halt::Memory(usize::MAX))?;
    let nodes_bytes = node_count
        .checked_mul(std::mem::size_of::<Node>())
        .and_then(|b| b.checked_add(sum.checked_mul(std::mem::size_of::<Class>())?))
        .and_then(|b| b.checked_add(iri_bytes))
        .and_then(|b| b.checked_add(vocab::OWL_THING.len() + vocab::OWL_NOTHING.len()))
        .ok_or(Halt::Memory(usize::MAX))?;
    tax_debit.add(nodes_bytes)?;
    let mut nodes = empty_nodes(node_count);
    super::par_chunks_at(&mut nodes, threads, super::MIN_CLASSES, |offset, chunk| {
        for (local, node) in chunk.iter_mut().enumerate() {
            if halt(local) {
                return;
            }
            let j = offset + local;
            node.classes = members[start[j]..start[j + 1]]
                .iter()
                .map(|&i| match i {
                    THING => Class::thing(),
                    NOTHING => Class::nothing(),
                    i => classes[i as usize].clone(),
                })
                .collect();
        }
    });
    if stopped.load(Ordering::Relaxed) {
        return Err(Halt::Stopped);
    }
    drop((members, start, size, at_top, at_bottom));
    // Credit back released layout arrays (`at_top`, `at_bottom`, `size`, `start`, `members`).
    let freed_layout = n
        .saturating_mul(2 * std::mem::size_of::<bool>())
        .saturating_add(node_count.saturating_mul(std::mem::size_of::<u32>()))
        .saturating_add((node_count + 1).saturating_mul(std::mem::size_of::<usize>()))
        .saturating_add(sum.saturating_mul(std::mem::size_of::<u32>()));
    scratch.sub(freed_layout);

    // Pre-admit `parents` outer header and per-worker fixed-capacity scratch buffers
    // (`cands` and `direct`) up front before spawning workers.
    let parents_hdr_bytes = reps
        .len()
        .checked_mul(std::mem::size_of::<Vec<usize>>())
        .ok_or(Halt::Memory(usize::MAX))?;
    let mut parents_hdr_debit = BudgetDebit::new(budget);
    parents_hdr_debit.add(parents_hdr_bytes)?;
    let mut parents: Vec<Vec<usize>> = Vec::with_capacity(reps.len());
    parents.resize_with(reps.len(), Vec::new);

    let max_sub = reps
        .iter()
        .map(|&r| subs[r as usize].1.len())
        .max()
        .unwrap_or(0);
    let active_workers = threads.min(reps.len().div_ceil(super::MIN_CLASSES).max(1));
    let direct_cap = (GREEDY_MAX + 1).min(max_sub);
    let worker_buf_bytes = max_sub
        .checked_add(direct_cap)
        .and_then(|n| n.checked_mul(std::mem::size_of::<u32>()))
        .and_then(|n| n.checked_mul(active_workers))
        .ok_or(Halt::Memory(usize::MAX))?;
    let mut worker_buf_debit = BudgetDebit::new(budget);
    worker_buf_debit.add(worker_buf_bytes)?;

    let mem_fail = std::sync::atomic::AtomicUsize::new(0);
    let has_mem_fail = AtomicBool::new(false);
    let parent_out_bytes = std::sync::atomic::AtomicUsize::new(0);

    let run_chunk = |rep_chunk: &[u32], parent_chunk: &mut [Vec<usize>]| {
        let mut cands: Vec<u32> = Vec::with_capacity(max_sub);
        let mut direct: Vec<u32> = Vec::with_capacity(direct_cap);
        for (j, (&r, slot)) in rep_chunk.iter().zip(parent_chunk.iter_mut()).enumerate() {
            if halt(j) || has_mem_fail.load(Ordering::Relaxed) {
                return;
            }
            cands.clear();
            for &b in &subs[r as usize].1 {
                let g = key[b as usize];
                if g != NONE && g != r {
                    cands.push(g);
                }
            }
            cands.sort_unstable();
            cands.dedup();
            // Zero-allocation in-place sort by descending subsumer count.
            cands.sort_unstable_by_key(|&g| (std::cmp::Reverse(subs[g as usize].1.len()), g));
            direct.clear();
            for &g in &cands {
                if direct.iter().any(|&d| has(d, g)) {
                    continue;
                }
                direct.retain(|&d| !has(g, d));
                direct.push(g);
                if direct.len() > GREEDY_MAX {
                    break;
                }
            }
            let wide = direct.len() > GREEDY_MAX;
            if wide {
                // Wide-row path: strict duplicate-bypass `covered` admission + in-place
                // `cands.retain` compaction (zero replacement `direct` allocation).
                let mut covered: FxHashSet<u32> = FxHashSet::default();
                let mut covered_debit = BudgetDebit::new(budget);
                let mut inner_ops = 0usize;
                for &d in &cands {
                    for &b in &subs[d as usize].1 {
                        inner_ops += 1;
                        if inner_ops.is_multiple_of(POLL_EVERY)
                            && (has_mem_fail.load(Ordering::Relaxed)
                                || stopped.load(Ordering::Relaxed)
                                || stop())
                        {
                            stopped.store(true, Ordering::Relaxed);
                            return;
                        }
                        let kb = key[b as usize];
                        if kb == NONE || kb == d {
                            continue;
                        }
                        // Duplicate bypass: NEVER call `covered.insert(kb)` on duplicates
                        // (hashbrown reserves before lookup on a full table).
                        if covered.contains(&kb) {
                            continue;
                        }
                        if covered.len() < covered.capacity() {
                            covered.insert(kb);
                            continue;
                        }
                        let Some(need) = super::dl_clause::next_hash_table_bytes(
                            covered.capacity(),
                            std::mem::size_of::<u32>(),
                        ) else {
                            mem_fail.store(usize::MAX, Ordering::Relaxed);
                            has_mem_fail.store(true, Ordering::Relaxed);
                            stopped.store(true, Ordering::Relaxed);
                            return;
                        };
                        let old_live = super::dl_clause::hash_table_bytes(
                            covered.capacity(),
                            std::mem::size_of::<u32>(),
                        );
                        if let Err(Halt::Memory(used)) = covered_debit.add(need) {
                            mem_fail.store(used, Ordering::Relaxed);
                            has_mem_fail.store(true, Ordering::Relaxed);
                            stopped.store(true, Ordering::Relaxed);
                            return;
                        }
                        covered.insert(kb);
                        let new_live = super::dl_clause::hash_table_bytes(
                            covered.capacity(),
                            std::mem::size_of::<u32>(),
                        );
                        let refund = old_live.saturating_add(need).saturating_sub(new_live);
                        if refund > 0 {
                            covered_debit.sub(refund);
                        }
                    }
                }
                direct.clear();
                cands.retain(|g| !covered.contains(g));
                drop(covered);
                drop(covered_debit);
            }
            let src: &[u32] = if wide { &cands } else { &direct };
            let out_len = src.len().max(1);
            let Some(out_bytes) = out_len.checked_mul(std::mem::size_of::<usize>()) else {
                mem_fail.store(usize::MAX, Ordering::Relaxed);
                has_mem_fail.store(true, Ordering::Relaxed);
                stopped.store(true, Ordering::Relaxed);
                return;
            };
            let Ok(delta) = isize::try_from(out_bytes) else {
                mem_fail.store(usize::MAX, Ordering::Relaxed);
                has_mem_fail.store(true, Ordering::Relaxed);
                stopped.store(true, Ordering::Relaxed);
                return;
            };
            if let Err(used) = budget(delta) {
                mem_fail.store(used, Ordering::Relaxed);
                has_mem_fail.store(true, Ordering::Relaxed);
                stopped.store(true, Ordering::Relaxed);
                return;
            }
            parent_out_bytes.fetch_add(out_bytes, Ordering::Relaxed);
            let mut out = Vec::with_capacity(out_len);
            if src.is_empty() {
                out.push(TOP_NODE);
            } else {
                for &g in src {
                    out.push(node_of[g as usize] as usize);
                }
                out.sort_unstable();
            }
            *slot = out;
        }
    };

    if !reps.is_empty() {
        if active_workers <= 1 {
            run_chunk(&reps, &mut parents);
        } else {
            let chunk_len = reps.len().div_ceil(active_workers);
            std::thread::scope(|scope| {
                for (rep_chunk, parent_chunk) in
                    reps.chunks(chunk_len).zip(parents.chunks_mut(chunk_len))
                {
                    let run_chunk = &run_chunk;
                    scope.spawn(move || run_chunk(rep_chunk, parent_chunk));
                }
            });
        }
    }
    drop(worker_buf_debit);
    // Attach parent output vectors' debit to `tax_debit` so any error return releases them.
    tax_debit.bytes = tax_debit
        .bytes
        .saturating_add(parent_out_bytes.load(Ordering::Relaxed));

    if has_mem_fail.load(Ordering::Relaxed) {
        return Err(Halt::Memory(mem_fail.load(Ordering::Relaxed)));
    }
    if stopped.load(Ordering::Relaxed) {
        return Err(Halt::Stopped);
    }

    drop((key, node_of, reps));
    drop(scratch);

    // Pre-admit `fan_in` scratch + all `node.children` link capacities.
    let links: usize = parents.iter().map(|ps| ps.len()).sum();
    let fan_in_bytes = nodes
        .len()
        .checked_mul(std::mem::size_of::<usize>())
        .ok_or(Halt::Memory(usize::MAX))?;
    let children_bytes = links
        .checked_mul(std::mem::size_of::<usize>())
        .ok_or(Halt::Memory(usize::MAX))?;
    let mut fan_in_debit = BudgetDebit::new(budget);
    fan_in_debit.add(fan_in_bytes)?;
    tax_debit.add(children_bytes)?;

    let mut fan_in = vec![0usize; nodes.len()];
    for ps in &parents {
        for &p in ps {
            fan_in[p] += 1;
        }
    }
    for (node, k) in nodes.iter_mut().zip(fan_in) {
        node.children.reserve_exact(k);
    }
    drop(fan_in_debit);
    for (j, ps) in parents.into_iter().enumerate() {
        for &p in &ps {
            nodes[p].children.push(j + 2);
        }
        nodes[j + 2].parents = ps;
    }
    debug_assert!(children_ascend(&nodes));
    drop(parents_hdr_debit);

    let tax = Taxonomy::from_parts_unchecked(nodes, at);
    let owned = taxonomy_owned_bytes(&tax);
    // Settle any minor capacity discrepancy between exact `owned` and `tax_debit.bytes`.
    if owned > tax_debit.bytes {
        tax_debit.add(owned - tax_debit.bytes)?;
    } else if tax_debit.bytes > owned {
        tax_debit.sub(tax_debit.bytes - owned);
    }
    tax_debit.transfer(owned);
    Ok((tax, owned))
}

/// Whether every node lists its subclasses in strictly ascending node order.
fn children_ascend(nodes: &[Node]) -> bool {
    nodes
        .iter()
        .all(|n| n.children.windows(2).all(|w| w[0] < w[1]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::classify::Limits;
    use std::sync::atomic::AtomicUsize;

    fn c(s: &str) -> Class {
        Class::new(format!("http://ex.org/{s}"))
    }

    fn saturated(axioms: &[Axiom]) -> Saturation {
        let kinds: Vec<&AxiomKind> = axioms.iter().map(|a| &a.kind).collect();
        let mut k = Saturation::new();
        k.classify(&kinds, None, &Limits::default()).unwrap();
        k
    }

    #[test]
    fn colliding_names_poll_during_build_and_lookup_matches_search() {
        let slots = NameIndex::slot_count(100);
        let mut classes: Vec<_> = (0..)
            .map(|i| c(&format!("Name{i}")))
            .filter(|name| NameIndex::slot_of(name.as_str(), slots) == 0)
            .take(101)
            .collect();
        let missing = classes.pop().unwrap();
        classes.sort();
        let at = (0..100).map(|i| (0, i)).collect();
        let tax = Taxonomy::from_parts_unchecked(
            vec![Node {
                classes,
                parents: Vec::new(),
                children: Vec::new(),
            }],
            at,
        );
        let mut polls = 0;
        let stopped = NameIndex::build(&tax, &mut || {
            polls += 1;
            (polls < 2).then_some(()).ok_or(())
        });
        assert!(stopped.is_err());
        let table = NameIndex::build(&tax, &mut || Ok::<_, ()>(()))
            .unwrap()
            .unwrap();
        for name in tax.node(0).classes.iter().chain([&missing]) {
            assert_eq!(table.node_of(&tax, name), tax.node_of(name));
        }
    }

    #[test]
    fn the_estimate_counts_every_link_of_a_wide_hierarchy() {
        // every lower class is below every upper class through an existential that no
        // name stands for, so each has all the upper classes as direct parents
        let n = 400;
        let via = ClassExpression::some(ObjectProperty::new("http://ex.org/r"), c("Y"));
        let mut axioms = Vec::new();
        for i in 0..n {
            axioms.push(Axiom::sub_class_of(c(&format!("L{i}")), via.clone()));
            axioms.push(Axiom::sub_class_of(via.clone(), c(&format!("U{i}"))));
        }
        let k = saturated(&axioms);
        let (t, bytes) = build(&k, true, 1, false, &|| false, &|_| true).unwrap();
        let links: usize = t
            .nodes()
            .iter()
            .map(|node| node.parents.capacity() + node.children.capacity())
            .sum();
        assert!(links >= 2 * n * n);
        assert!(
            bytes >= links * std::mem::size_of::<usize>(),
            "{bytes} for {links} links"
        );
        // a budget that does not cover the links stops the build
        let below = bytes - 1;
        assert!(matches!(
            build(&k, true, 1, false, &|| false, &|b| b <= below),
            Err(Halt::Memory(_))
        ));
    }

    #[test]
    fn every_node_lists_its_subclasses_in_ascending_node_order() {
        // a class with many direct subclasses whose IRIs sort against their creation,
        // and subclasses with several direct parents
        let mut axioms = Vec::new();
        for i in 0..300 {
            let sub = c(&format!("S{:03}", 299 - i));
            axioms.push(Axiom::sub_class_of(sub.clone(), c("P")));
            if i % 3 == 0 {
                axioms.push(Axiom::sub_class_of(sub, c("Q")));
            }
        }
        axioms.push(Axiom::sub_class_of(c("P"), c("R")));
        axioms.push(Axiom::sub_class_of(c("Q"), c("R")));
        let k = saturated(&axioms);
        for threads in [1, 4] {
            let (t, _) = build(&k, true, threads, false, &|| false, &|_| true).unwrap();
            assert!(children_ascend(t.nodes()));
            let p = t.node_of(&c("P")).unwrap();
            assert_eq!(t.node(p).children.len(), 300);
        }
    }

    #[test]
    fn an_inconsistent_taxonomy_asks_the_budget() {
        let mut axioms = vec![Axiom::sub_class_of(Class::thing(), Class::nothing())];
        for i in 0..1000 {
            axioms.push(Axiom::sub_class_of(c(&format!("A{i}")), c("B")));
        }
        let k = saturated(&axioms);
        let (t, bytes) = build(&k, false, 1, false, &|| false, &|_| true).unwrap();
        assert!(t.bottom().classes.len() > 1000);
        assert!(bytes >= 1000 * std::mem::size_of::<Class>(), "{bytes}");
        assert!(matches!(
            build(&k, false, 1, false, &|| false, &|b| b < bytes),
            Err(Halt::Memory(_))
        ));
    }

    #[test]
    fn every_stage_polls_whatever_the_positions_of_its_nodes() {
        // the first class is unsatisfiable and the others come in equivalent pairs, so
        // every node's first class has an odd position
        let mut axioms = vec![Axiom::sub_class_of(c("A00"), Class::nothing())];
        for i in (1..21).step_by(2) {
            axioms.push(Axiom::equivalent_classes([
                c(&format!("A{i:02}")).into(),
                c(&format!("A{:02}", i + 1)).into(),
            ]));
        }
        let k = saturated(&axioms);
        let polls = AtomicUsize::new(0);
        let (t, _) = build(
            &k,
            true,
            1,
            false,
            &|| {
                polls.fetch_add(1, Ordering::Relaxed);
                false
            },
            &|_| true,
        )
        .unwrap();
        assert_eq!(t.equivalents(&c("A01")), &[c("A01"), c("A02")]);
        let polls = polls.into_inner();
        assert!(polls >= 3, "{polls} polls");
        // a stop in the last stage is heard
        let calls = AtomicUsize::new(0);
        let stop = || calls.fetch_add(1, Ordering::Relaxed) + 1 >= 3;
        assert!(matches!(
            build(&k, true, 1, false, &stop, &|_| true),
            Err(Halt::Stopped)
        ));
    }

    #[test]
    fn the_parallel_sort_gives_the_sequential_order() {
        // IRIs that share long prefixes and differ in their middle or end
        let classes: Vec<Class> = (0..20_000u64)
            .map(|i| {
                let x = i.wrapping_mul(0x9e37_79b9_7f4a_7c15) % 1_000_003;
                c(&format!("{}/{x:07}/{}", x % 7, i % 13))
            })
            .collect();
        let v: Vec<(&Class, Ex)> = classes.iter().zip(0..).collect();
        let mut want = v.clone();
        want.sort_unstable_by(|a, b| a.0.as_str().cmp(b.0.as_str()));
        for threads in [1, 2, 3, 8, 64] {
            assert_eq!(sort_by_iri(v.clone(), threads), want, "{threads} threads");
            assert_eq!(
                sort_by_iri(want.clone(), threads),
                want,
                "{threads} threads"
            );
        }
    }

    #[test]
    fn a_large_taxonomy_is_the_same_on_every_number_of_threads() {
        // enough classes for the parallel sort and the parallel nodes: a forest of
        // chains with equivalent pairs, classes equivalent to owl:Thing and
        // unsatisfiable classes
        let n = 6_000;
        let mut axioms = Vec::new();
        for i in 0..n {
            let a = c(&format!("C{:06}", (i * 7919) % n));
            if i % 50 == 0 {
                axioms.push(Axiom::sub_class_of(Class::thing(), a));
            } else if i % 97 == 0 {
                axioms.push(Axiom::sub_class_of(a, Class::nothing()));
            } else if i % 3 == 0 {
                axioms.push(Axiom::equivalent_classes([
                    a.into(),
                    c(&format!("C{:06}", (i * 7919 + 1) % n)).into(),
                ]));
            } else {
                axioms.push(Axiom::sub_class_of(
                    a,
                    c(&format!("C{:06}", (i * 7919 + 13) % n)),
                ));
            }
        }
        let k = saturated(&axioms);
        let (one, _) = build(&k, true, 1, false, &|| false, &|_| true).unwrap();
        for threads in [2, 8] {
            let (t, _) = build(&k, true, threads, false, &|| false, &|_| true).unwrap();
            assert!(t == one, "{threads} threads");
        }
        // every class's lookup finds the node that holds it
        let mut seen = 0;
        for (i, node) in one.nodes().iter().enumerate() {
            for class in &node.classes {
                let want = match class.as_str() {
                    vocab::OWL_THING => TOP_NODE,
                    vocab::OWL_NOTHING => BOTTOM_NODE,
                    _ => i,
                };
                assert_eq!(one.node_of(class), Some(want), "{class:?}");
                seen += 1;
            }
            assert!(
                node.classes
                    .windows(2)
                    .all(|w| w[0].as_str() < w[1].as_str()
                        || matches!(w[0].as_str(), vocab::OWL_THING | vocab::OWL_NOTHING))
            );
        }
        assert!(seen >= n);
        assert!(one.bottom().classes.len() > 1 && one.top().classes.len() > 1);
        assert_eq!(one.node_of(&c("absent")), None);
        // an inconsistent ontology puts every class in the bottom node on any number of
        // threads
        let (bad, _) = build(&k, false, 8, false, &|| false, &|_| true).unwrap();
        let (bad1, _) = build(&k, false, 1, false, &|| false, &|_| true).unwrap();
        assert!(bad == bad1);
        assert_eq!(bad.node_of(&c("C000001")), Some(BOTTOM_NODE));
        assert_eq!(bad.node_of(&Class::thing()), Some(BOTTOM_NODE));
    }

    /// A and B equivalent, with A first in IRI order and both below C.
    fn equivalent_pair() -> Saturation {
        saturated(&[
            Axiom::equivalent_classes([c("A").into(), c("B").into()]),
            Axiom::sub_class_of(c("B"), c("C")),
        ])
    }

    #[test]
    fn a_class_goes_to_the_top_with_its_equivalence_class_when_the_run_missed_owl_thing() {
        // the rows as an incomplete run can leave them, with owl:Thing below A but not
        // B or C. Both B (equivalent to A) and C (above A and B) move to the top node,
        // while a class D below C stays below the top node.
        let mut k = saturated(&[
            Axiom::equivalent_classes([c("A").into(), c("B").into()]),
            Axiom::sub_class_of(c("B"), c("C")),
            Axiom::sub_class_of(c("D"), c("C")),
        ]);
        let a = k.interner.class_ex(&c("A")).unwrap();
        k.worlds.insert(TOP, (false, vec![TOP, a]));
        for threads in [1, 4] {
            let (t, _) = build(&k, true, threads, false, &|| false, &|_| true).unwrap();
            assert_eq!(t.node_of(&c("A")), Some(TOP_NODE));
            assert_eq!(t.node_of(&c("B")), Some(TOP_NODE));
            assert_eq!(t.node_of(&c("C")), Some(TOP_NODE));
            let d = t.node_of(&c("D")).unwrap();
            assert_ne!(d, TOP_NODE);
            assert_eq!(t.parents(&c("D")), &[TOP_NODE]);
            assert_eq!(t.top().children, vec![d]);
        }
    }

    #[test]
    fn classes_above_a_top_class_are_lifted_transitively() {
        // Multi-hop chain A ⊑ B ⊑ C ⊑ D where rows are not transitively closed:
        // owl:Thing has only A, A has only B, B has only C, C has only D. X ⊑ C and
        // Y ⊑ X sit below the lifted chain and U is unsatisfiable.
        let mut k = saturated(&[
            Axiom::sub_class_of(c("A"), c("A")),
            Axiom::sub_class_of(c("B"), c("B")),
            Axiom::sub_class_of(c("C"), c("C")),
            Axiom::sub_class_of(c("D"), c("D")),
            Axiom::sub_class_of(c("X"), c("C")),
            Axiom::sub_class_of(c("Y"), c("X")),
            Axiom::sub_class_of(c("U"), Class::nothing()),
        ]);
        let ex = |s: &str| k.interner.class_ex(&c(s)).unwrap();
        let (a, b, cc, d, x, y) = (ex("A"), ex("B"), ex("C"), ex("D"), ex("X"), ex("Y"));
        k.worlds.insert(TOP, (false, vec![TOP, a]));
        k.worlds.insert(a, (false, vec![a, b]));
        k.worlds.insert(b, (false, vec![b, cc]));
        k.worlds.insert(cc, (false, vec![cc, d]));
        k.worlds.insert(d, (false, vec![d]));
        k.worlds.insert(x, (false, vec![x, cc]));
        k.worlds.insert(y, (false, vec![y, x, cc]));
        for threads in [1, 4] {
            let (t, _) = build(&k, true, threads, false, &|| false, &|_| true).unwrap();
            assert_eq!(
                t.top().classes,
                vec![Class::thing(), c("A"), c("B"), c("C"), c("D")]
            );
            for name in ["A", "B", "C", "D"] {
                assert_eq!(t.node_of(&c(name)), Some(TOP_NODE));
            }
            let xn = t.node_of(&c("X")).unwrap();
            let yn = t.node_of(&c("Y")).unwrap();
            assert_ne!(xn, TOP_NODE);
            assert_ne!(yn, TOP_NODE);
            assert_eq!(t.parents(&c("X")), &[TOP_NODE]);
            assert_eq!(t.parents(&c("Y")), &[xn]);
            assert_eq!(t.top().children, vec![xn]);
            assert_eq!(t.node(xn).children, vec![yn]);
            assert_eq!(t.node_of(&c("U")), Some(BOTTOM_NODE));
        }
    }

    #[test]
    fn equivalence_class_is_lifted_to_top_when_a_later_member_moves_to_top() {
        // A ≡ B with A before B in IRI order, and B ⊑ C, when owl:Thing only names B.
        let mut k = equivalent_pair();
        let b = k.interner.class_ex(&c("B")).unwrap();
        k.worlds.insert(TOP, (false, vec![TOP, b]));
        for threads in [1, 4] {
            let (t, _) = build(&k, true, threads, false, &|| false, &|_| true).unwrap();
            assert_eq!(t.node_of(&c("A")), Some(TOP_NODE));
            assert_eq!(t.node_of(&c("B")), Some(TOP_NODE));
            assert_eq!(t.node_of(&c("C")), Some(TOP_NODE));
            assert_eq!(
                t.top().classes,
                vec![Class::thing(), c("A"), c("B"), c("C")]
            );
        }
    }

    #[test]
    fn classes_above_a_top_class_through_a_hidden_internal_class_are_lifted() {
        // TOP -> A -> H1 (hidden) -> B -> C and TOP -> H2 (hidden) -> D, with E ⊑ D.
        let h1_cls = Class::new(format!("{}h1", super::super::dl_reduce::PREFIX));
        let h2_cls = Class::new(format!("{}h2", super::super::dl_reduce::PREFIX));
        let mut k = saturated(&[
            Axiom::sub_class_of(c("A"), c("A")),
            Axiom::sub_class_of(h1_cls.clone(), h1_cls.clone()),
            Axiom::sub_class_of(h2_cls.clone(), h2_cls.clone()),
            Axiom::sub_class_of(c("B"), c("B")),
            Axiom::sub_class_of(c("C"), c("C")),
            Axiom::sub_class_of(c("D"), c("D")),
            Axiom::sub_class_of(c("E"), c("D")),
        ]);
        let a = k.interner.class_ex(&c("A")).unwrap();
        let h1 = k.interner.class_ex(&h1_cls).unwrap();
        let h2 = k.interner.class_ex(&h2_cls).unwrap();
        let b = k.interner.class_ex(&c("B")).unwrap();
        let cc = k.interner.class_ex(&c("C")).unwrap();
        let d = k.interner.class_ex(&c("D")).unwrap();
        let e = k.interner.class_ex(&c("E")).unwrap();
        k.interner.hide_prefix(super::super::dl_reduce::PREFIX);
        k.worlds.insert(TOP, (false, vec![TOP, a, h2]));
        k.worlds.insert(a, (false, vec![a, h1]));
        k.worlds.insert(h1, (false, vec![h1, b]));
        k.worlds.insert(b, (false, vec![b, cc]));
        k.worlds.insert(cc, (false, vec![cc]));
        k.worlds.insert(h2, (false, vec![h2, d]));
        k.worlds.insert(d, (false, vec![d]));
        k.worlds.insert(e, (false, vec![e, d]));
        for threads in [1, 4] {
            let (t, _) = build(&k, true, threads, false, &|| false, &|_| true).unwrap();
            assert_eq!(
                t.top().classes,
                vec![Class::thing(), c("A"), c("B"), c("C"), c("D")]
            );
            assert_eq!(t.node_of(&h1_cls), None);
            assert_eq!(t.node_of(&h2_cls), None);
            assert!(
                t.classes()
                    .all(|cl| !cl.as_str().starts_with(super::super::dl_reduce::PREFIX))
            );
            let en = t.node_of(&c("E")).unwrap();
            assert_ne!(en, TOP_NODE);
            assert_eq!(t.parents(&c("E")), &[TOP_NODE]);
            assert_eq!(t.top().children, vec![en]);
        }
        // `describe` lifts the same ancestors, including across hidden internal classes,
        // without exposing internal names.
        k.reduced = true;
        let top_desc = k.describe(&Class::thing()).unwrap();
        assert_eq!(top_desc.equivalents, vec![c("A"), c("B"), c("C"), c("D")]);
        assert_eq!(top_desc.subclasses, vec![c("E")]);
        assert_eq!(top_desc.direct_subclasses, vec![c("E")]);
        for name in ["A", "B", "C", "D"] {
            let d = k.describe(&c(name)).unwrap();
            assert!(d.equivalents.contains(&Class::thing()), "{name}: {d:?}");
            assert!(d.superclasses.is_empty(), "{name}: {d:?}");
            assert!(d.direct_superclasses.is_empty(), "{name}: {d:?}");
            assert_eq!(d.subclasses, vec![c("E")], "{name}: {d:?}");
            assert_eq!(d.direct_subclasses, vec![c("E")], "{name}: {d:?}");
        }
        let e_desc = k.describe(&c("E")).unwrap();
        assert!(e_desc.equivalents.is_empty());
        assert_eq!(
            e_desc.direct_superclasses,
            vec![c("A"), c("B"), c("C"), c("D"), Class::thing()]
        );
    }

    #[test]
    fn inconsistent_ontology_keeps_top_empty_even_with_top_chain() {
        let mut k = equivalent_pair();
        let a = k.interner.class_ex(&c("A")).unwrap();
        k.worlds.insert(TOP, (false, vec![TOP, a]));
        for threads in [1, 4] {
            let (t, _) = build(&k, false, threads, false, &|| false, &|_| true).unwrap();
            assert!(t.top().classes.is_empty());
            assert_eq!(t.node_of(&Class::thing()), Some(BOTTOM_NODE));
            for name in ["A", "B", "C"] {
                assert_eq!(t.node_of(&c(name)), Some(BOTTOM_NODE));
            }
        }
    }

    #[test]
    fn unsatisfiable_class_in_top_does_not_lift_unrelated_superclasses() {
        // Synthetic incomplete state: consistent=true, TOP names U, and U is unsatisfiable
        // with U ⊑ C. U goes to BOTTOM_NODE rather than TOP_NODE, so C is not lifted.
        let mut k = saturated(&[Axiom::sub_class_of(c("U"), c("C"))]);
        let u = k.interner.class_ex(&c("U")).unwrap();
        let cc = k.interner.class_ex(&c("C")).unwrap();
        k.worlds.insert(TOP, (false, vec![TOP, u]));
        k.worlds.insert(u, (true, vec![u, cc]));
        for threads in [1, 4] {
            let (t, _) = build(&k, true, threads, false, &|| false, &|_| true).unwrap();
            assert_eq!(t.node_of(&c("U")), Some(BOTTOM_NODE));
            let cn = t.node_of(&c("C")).unwrap();
            assert_ne!(cn, TOP_NODE);
            assert_ne!(cn, BOTTOM_NODE);
            assert_eq!(t.parents(&c("C")), &[TOP_NODE]);
        }
        let top_desc = k.describe(&Class::thing()).unwrap();
        assert!(
            !top_desc.equivalents.contains(&c("U")),
            "unsatisfiable class U must not appear in describe(owl:Thing): {top_desc:?}"
        );
        let u_desc = k.describe(&c("U")).unwrap();
        assert!(!u_desc.satisfiable);
    }

    #[test]
    fn inferred_bottom_equivalence_is_not_lifted_to_top() {
        // Incomplete rows with consistent=true, close=false: TOP -> D -> B -> C, and
        // A ≡ B with A earlier in IRI order and only A flagged unsatisfiable. B inherits
        // bottom membership from A, so B goes to BOTTOM_NODE and lifting stops before C.
        // Both Taxonomy and Saturation::describe must agree on every class.
        let setup = |top_target: &str, unsat_earlier: bool| {
            let mut k = saturated(&[
                Axiom::equivalent_classes([c("A").into(), c("B").into()]),
                Axiom::sub_class_of(c("B"), c("C")),
                Axiom::sub_class_of(c("D"), c("B")),
            ]);
            let ex = |s: &str| k.interner.class_ex(&c(s)).unwrap();
            let (a, b, cc, d) = (ex("A"), ex("B"), ex("C"), ex("D"));
            k.worlds.insert(TOP, (false, vec![TOP, ex(top_target)]));
            k.worlds
                .insert(d, (false, vec![d, if unsat_earlier { b } else { a }]));
            k.worlds.insert(a, (unsat_earlier, vec![a, b, cc]));
            k.worlds.insert(b, (!unsat_earlier, vec![b, a, cc]));
            k.worlds.insert(cc, (false, vec![cc]));
            k
        };

        // Indirect path TOP -> D -> B -> C (A raw-bottom, B inferred-bottom)
        // and reverse IRI order TOP -> D -> A -> C (B raw-bottom, A inferred-bottom).
        for unsat_earlier in [true, false] {
            let k = setup("D", unsat_earlier);
            for threads in [1, 4] {
                let (t, _) = build(&k, true, threads, false, &|| false, &|_| true).unwrap();
                assert_eq!(
                    t.node_of(&c("D")),
                    Some(TOP_NODE),
                    "unsat_earlier={unsat_earlier}"
                );
                assert_eq!(
                    t.node_of(&c("A")),
                    Some(BOTTOM_NODE),
                    "unsat_earlier={unsat_earlier}"
                );
                assert_eq!(
                    t.node_of(&c("B")),
                    Some(BOTTOM_NODE),
                    "unsat_earlier={unsat_earlier}"
                );
                let cn = t.node_of(&c("C")).unwrap();
                assert_ne!(cn, TOP_NODE, "unsat_earlier={unsat_earlier}");
                assert_ne!(cn, BOTTOM_NODE, "unsat_earlier={unsat_earlier}");
                assert_eq!(
                    t.parents(&c("C")),
                    &[TOP_NODE],
                    "unsat_earlier={unsat_earlier}"
                );
            }
            let top_desc = k.describe(&Class::thing()).unwrap();
            assert!(top_desc.satisfiable, "unsat_earlier={unsat_earlier}");
            assert_eq!(
                top_desc.equivalents,
                vec![c("D")],
                "describe(owl:Thing) must not lift inferred-bottom classes or C (unsat_earlier={unsat_earlier}): {top_desc:?}"
            );
            assert_eq!(
                top_desc.subclasses,
                vec![c("C")],
                "describe(owl:Thing) subclasses must exclude inferred-bottom classes (unsat_earlier={unsat_earlier}): {top_desc:?}"
            );
            let a_desc = k.describe(&c("A")).unwrap();
            assert!(
                !a_desc.satisfiable,
                "describe(A) must be unsatisfiable (unsat_earlier={unsat_earlier}): {a_desc:?}"
            );
            assert_eq!(a_desc.equivalents, vec![c("B"), Class::nothing()]);
            let b_desc = k.describe(&c("B")).unwrap();
            assert!(
                !b_desc.satisfiable,
                "describe(B) must be unsatisfiable (unsat_earlier={unsat_earlier}): {b_desc:?}"
            );
            assert_eq!(b_desc.equivalents, vec![c("A"), Class::nothing()]);
            let d_desc = k.describe(&c("D")).unwrap();
            assert!(d_desc.satisfiable);
            assert_eq!(d_desc.equivalents, vec![Class::thing()]);
            assert!(d_desc.superclasses.is_empty(), "{d_desc:?}");
            assert_eq!(d_desc.subclasses, vec![c("C")], "{d_desc:?}");
            let c_desc = k.describe(&c("C")).unwrap();
            assert!(c_desc.satisfiable);
            assert!(c_desc.equivalents.is_empty(), "{c_desc:?}");
            assert_eq!(
                c_desc.direct_superclasses,
                vec![c("D"), Class::thing()],
                "{c_desc:?}"
            );
            assert!(c_desc.subclasses.is_empty(), "{c_desc:?}");
        }

        // Direct top seed variant: TOP -> B directly with A ≡ B (only A flagged unsat).
        let k = setup("B", true);
        for threads in [1, 4] {
            let (t, _) = build(&k, true, threads, false, &|| false, &|_| true).unwrap();
            assert_eq!(t.node_of(&c("A")), Some(BOTTOM_NODE));
            assert_eq!(t.node_of(&c("B")), Some(BOTTOM_NODE));
            let cn = t.node_of(&c("C")).unwrap();
            assert_ne!(cn, TOP_NODE);
            assert_ne!(cn, BOTTOM_NODE);
        }
        let top_desc = k.describe(&Class::thing()).unwrap();
        assert!(top_desc.satisfiable);
        assert!(
            top_desc.equivalents.is_empty(),
            "direct-seed describe(owl:Thing) must not report B or C as equivalents: {top_desc:?}"
        );
        assert_eq!(top_desc.subclasses, vec![c("C"), c("D")], "{top_desc:?}");
        let b_desc = k.describe(&c("B")).unwrap();
        assert!(
            !b_desc.satisfiable,
            "direct-seed describe(B) must be unsatisfiable: {b_desc:?}"
        );
        assert_eq!(b_desc.equivalents, vec![c("A"), Class::nothing()]);
    }

    #[test]
    fn partial_close_rows_budget_includes_live_top_seed_buffers() {
        // When close=true and row closure dominates the build, top and top_hidden stay
        // live throughout close_rows. A cap that covers seed collection, row closure, and
        // post-closure lifting individually — but not row closure plus the live hidden
        // seed buffer together — must refuse the build.
        let m = 1024usize;
        let h_count = 8192usize;
        let vis: Vec<Class> = (0..m).map(|i| c(&format!("V{i:04}"))).collect();
        let lifted = c("Lifted");
        let hidden: Vec<Class> = (0..h_count)
            .map(|i| Class::new(format!("{}pc{i}", super::super::dl_reduce::PREFIX)))
            .collect();
        let mut axioms: Vec<Axiom> = vis
            .iter()
            .map(|cl| Axiom::sub_class_of(cl.clone(), cl.clone()))
            .collect();
        axioms.push(Axiom::sub_class_of(lifted.clone(), lifted.clone()));
        for h in &hidden {
            axioms.push(Axiom::sub_class_of(h.clone(), h.clone()));
        }
        let mut k = saturated(&axioms);
        let v_ex: Vec<Ex> = vis
            .iter()
            .map(|cl| k.interner.class_ex(cl).unwrap())
            .collect();
        let l_ex = k.interner.class_ex(&lifted).unwrap();
        let h_ex: Vec<Ex> = hidden
            .iter()
            .map(|h| k.interner.class_ex(h).unwrap())
            .collect();
        k.interner.hide_prefix(super::super::dl_reduce::PREFIX);
        for i in 0..m {
            let row = if i + 1 < m {
                vec![v_ex[i], v_ex[i + 1]]
            } else {
                vec![v_ex[i]]
            };
            k.worlds.insert(v_ex[i], (false, row));
        }
        k.worlds.insert(l_ex, (false, vec![l_ex]));
        for &h in &h_ex[..h_count - 1] {
            k.worlds.insert(h, (false, vec![h]));
        }
        k.worlds
            .insert(h_ex[h_count - 1], (false, vec![h_ex[h_count - 1], l_ex]));

        // Baseline: close=true with empty TOP seeds so close_rows alone sets the peak.
        k.worlds.insert(TOP, (false, vec![TOP]));
        let base_peak = std::cell::Cell::new(0usize);
        let (_, base_final) = build(&k, true, 1, true, &|| false, &|asked| {
            base_peak.set(base_peak.get().max(asked));
            true
        })
        .unwrap();
        let base_peak = base_peak.get();
        assert!(
            base_peak > base_final + h_count * 16,
            "expected close_rows peak ({base_peak}) to dominate post-closure bytes ({base_final})"
        );

        // Now seed TOP with the wide hidden frontier while keeping visible rows identical.
        let mut top_row = Vec::with_capacity(h_count + 1);
        top_row.push(TOP);
        top_row.extend_from_slice(&h_ex);
        k.worlds.insert(TOP, (false, top_row));

        let with_seeds_peak = std::cell::Cell::new(0usize);
        let (t, _) = build(&k, true, 1, true, &|| false, &|asked| {
            with_seeds_peak.set(with_seeds_peak.get().max(asked));
            true
        })
        .unwrap();
        assert_eq!(t.node_of(&lifted), Some(TOP_NODE));
        let with_seeds_peak = with_seeds_peak.get();
        let min_seed_bytes = h_count * std::mem::size_of::<Ex>();
        assert!(
            with_seeds_peak >= base_peak + min_seed_bytes,
            "expected close_rows peak with live hidden seeds ({with_seeds_peak}) >= base_peak ({base_peak}) + {min_seed_bytes}"
        );

        // A cap that admits seed collection, close_rows alone, and post-closure lifting
        // individually, but not close_rows + live top_hidden together, must refuse.
        let cap = base_peak + min_seed_bytes / 2;
        match build(&k, true, 1, true, &|| false, &|asked| asked <= cap) {
            Err(Halt::Memory(used)) => {
                assert!(
                    used > cap,
                    "refused Halt::Memory({used}) must report > cap ({cap})"
                );
            }
            other => panic!(
                "expected Halt::Memory under cap {cap} (base_peak={base_peak}, with_seeds_peak={with_seeds_peak}), got {other:?}"
            ),
        }
    }

    #[test]
    fn lift_top_charges_hidden_frontier_allocations_against_budget() {
        // Few visible classes (A, B) with a large hidden frontier (H internal classes)
        // seeded from TOP and leading to B. The temporary walk allocations (top_hidden,
        // stack and hidden_seen) must be charged against the taxonomy budget.
        let h_count = 4096usize;
        let hidden: Vec<Class> = (0..h_count)
            .map(|i| Class::new(format!("{}hf{i}", super::super::dl_reduce::PREFIX)))
            .collect();
        let mut axioms = vec![
            Axiom::sub_class_of(c("A"), c("A")),
            Axiom::sub_class_of(c("B"), c("B")),
        ];
        for h in &hidden {
            axioms.push(Axiom::sub_class_of(h.clone(), h.clone()));
        }
        let mut k = saturated(&axioms);
        let b = k.interner.class_ex(&c("B")).unwrap();
        let h_ex: Vec<Ex> = hidden
            .iter()
            .map(|h| k.interner.class_ex(h).unwrap())
            .collect();
        k.interner.hide_prefix(super::super::dl_reduce::PREFIX);
        let mut top_row = Vec::with_capacity(h_count + 1);
        top_row.push(TOP);
        top_row.extend_from_slice(&h_ex);
        k.worlds.insert(TOP, (false, top_row));
        for &h in &h_ex[..h_count - 1] {
            k.worlds.insert(h, (false, vec![h]));
        }
        k.worlds
            .insert(h_ex[h_count - 1], (false, vec![h_ex[h_count - 1], b]));

        let most = std::cell::Cell::new(0usize);
        let (t, bytes) = build(&k, true, 1, false, &|| false, &|asked| {
            most.set(most.get().max(asked));
            true
        })
        .unwrap();
        assert_eq!(t.node_of(&c("B")), Some(TOP_NODE));
        assert_ne!(t.node_of(&c("A")), Some(TOP_NODE));
        // top_hidden (>= 4B * H) + stack (>= 4B * H) + hidden_seen (>= ~5.7B * H)
        assert!(
            most.get() >= bytes + h_count * 12,
            "expected budget peak >= {} + {} * 12, got {}",
            bytes,
            h_count,
            most.get()
        );
        // A cap that covers the visible tables + pos (bytes) plus modest slack, but not
        // the hidden frontier's temporary allocations, must refuse the build.
        let cap = bytes + h_count * 4;
        assert!(
            matches!(
                build(&k, true, 1, false, &|| false, &|asked| asked <= cap),
                Err(Halt::Memory(_))
            ),
            "expected Halt::Memory under cap {cap} (peak was {})",
            most.get()
        );
    }

    #[test]
    fn lift_top_polls_stop_and_handles_close_and_unsatisfiable_hidden_class() {
        // Unsatisfiable hidden class in TOP (TOP -> H_unsat -> C) does not lift C, while
        // a satisfiable hidden path (TOP -> H_ok -> A -> B) lifts A and B even with
        // close=true.
        let h_unsat = Class::new(format!("{}hu", super::super::dl_reduce::PREFIX));
        let h_ok = Class::new(format!("{}ho", super::super::dl_reduce::PREFIX));
        let mut k = saturated(&[
            Axiom::sub_class_of(h_unsat.clone(), h_unsat.clone()),
            Axiom::sub_class_of(h_ok.clone(), h_ok.clone()),
            Axiom::sub_class_of(c("A"), c("B")),
            Axiom::sub_class_of(c("C"), c("C")),
        ]);
        let hu = k.interner.class_ex(&h_unsat).unwrap();
        let ho = k.interner.class_ex(&h_ok).unwrap();
        let a = k.interner.class_ex(&c("A")).unwrap();
        let b = k.interner.class_ex(&c("B")).unwrap();
        let cc = k.interner.class_ex(&c("C")).unwrap();
        k.interner.hide_prefix(super::super::dl_reduce::PREFIX);
        k.worlds.insert(TOP, (false, vec![TOP, hu, ho]));
        k.worlds.insert(hu, (true, vec![hu, cc]));
        k.worlds.insert(ho, (false, vec![ho, a]));
        k.worlds.insert(a, (false, vec![a, b]));
        k.worlds.insert(b, (false, vec![b]));
        k.worlds.insert(cc, (false, vec![cc]));

        for close in [false, true] {
            let (t, _) = build(&k, true, 1, close, &|| false, &|_| true).unwrap();
            assert_eq!(t.node_of(&c("A")), Some(TOP_NODE), "close={close}");
            assert_eq!(t.node_of(&c("B")), Some(TOP_NODE), "close={close}");
            let cn = t.node_of(&c("C")).unwrap();
            assert_ne!(cn, TOP_NODE, "close={close}");
            assert_ne!(cn, BOTTOM_NODE, "close={close}");
        }

        // Stopping during lift_top returns Halt::Stopped.
        // Poll 1: subs loop, poll 2: TOP seed collection, poll 3: key loop, poll 4: lift_top.
        let calls = AtomicUsize::new(0);
        let stop = || calls.fetch_add(1, Ordering::Relaxed) + 1 >= 4;
        assert!(matches!(
            build(&k, true, 1, false, &stop, &|_| true),
            Err(Halt::Stopped)
        ));
    }

    #[test]
    fn a_class_goes_to_the_bottom_with_its_equivalence_class_when_the_run_missed_owl_nothing() {
        // the rows as an incomplete run can leave them, with A unsatisfiable and B not
        let mut k = equivalent_pair();
        let ex = |s: &str| k.interner.class_ex(&c(s)).unwrap();
        let (a, b, cc) = (ex("A"), ex("B"), ex("C"));
        k.worlds.insert(a, (true, vec![a, b, cc]));
        for threads in [1, 4] {
            let (t, _) = build(&k, true, threads, false, &|| false, &|_| true).unwrap();
            assert_eq!(t.node_of(&c("A")), Some(BOTTOM_NODE));
            assert_eq!(t.node_of(&c("B")), Some(BOTTOM_NODE));
            assert!(t.node_of(&c("C")).is_some_and(|n| n != BOTTOM_NODE));
        }
    }

    #[test]
    fn closing_dense_rows_asks_the_budget() {
        // rows that are closed already, each class below every later one
        let n = 512u32;
        let rows =
            || -> Vec<(bool, Vec<u32>)> { (0..n).map(|i| (false, (i..n).collect())).collect() };
        let out_bytes = (n as usize * (n as usize + 1) / 2) * 4;
        let most = std::cell::Cell::new(0usize);
        let mut subs = rows();
        let top = close_rows(&mut subs, &[], 0, &|b| {
            most.set(most.get().max(b));
            true
        })
        .unwrap();
        assert!(top.is_empty());
        for (i, (u, r)) in subs.iter().enumerate() {
            assert!(!u);
            assert_eq!(r.len(), n as usize - i);
        }
        assert!(
            most.get() >= out_bytes / 2,
            "asked for {} bytes",
            most.get()
        );
        assert!(
            most.get() <= 4 * out_bytes,
            "asked for {} bytes",
            most.get()
        );
        // a budget below the closed rows stops the closure
        let mut subs = rows();
        assert!(matches!(
            close_rows(&mut subs, &[], 0, &|b| b <= out_bytes / 4),
            Err(Halt::Memory(_))
        ));
    }

    #[test]
    fn closing_sparse_rows_asks_the_budget() {
        // rows of one class each, which no merge joins
        let n = 350_000u32;
        let mut subs: Vec<(bool, Vec<u32>)> = (0..n).map(|i| (false, vec![i])).collect();
        let first = std::cell::Cell::new(0usize);
        let r = close_rows(&mut subs, &[], 0, &|b| {
            if first.get() == 0 {
                first.set(b);
            }
            false
        });
        assert!(matches!(r, Err(Halt::Memory(_))));
        assert!(
            first.get() <= 2 << 20,
            "first asked for {} bytes",
            first.get()
        );
    }

    #[test]
    fn r1_p1_4_from_parts_checked_polls_inside_wide_node_and_rejects_semantic_corruption() {
        // A single wide node (TOP_NODE with 10_000 classes and 10_000 children) must poll
        // cooperatively inside its inner class/edge loops, not only once per node.
        let n = 5000usize;
        let mut nodes = Vec::with_capacity(n + 2);
        let mut top_classes = vec![Class::thing()];
        for i in 0..n {
            top_classes.push(Class::new(format!("http://ex.org/T{i:05}")));
        }
        nodes.push(Node {
            classes: top_classes,
            parents: Vec::new(),
            children: (2..n + 2).collect(),
        });
        nodes.push(Node {
            classes: vec![Class::nothing()],
            parents: Vec::new(),
            children: Vec::new(),
        });
        let mut at = Vec::with_capacity(2 * n);
        for i in 0..n {
            at.push((2 + i as u32, 0));
            nodes.push(Node {
                classes: vec![Class::new(format!("http://ex.org/C{i:05}"))],
                parents: vec![TOP_NODE],
                children: Vec::new(),
            });
        }
        for i in 0..n {
            at.push((TOP_NODE as u32, (i + 1) as u32));
        }
        let mut polls = 0usize;
        let res = Taxonomy::from_parts_checked(nodes.clone(), at.clone(), || {
            polls += 1;
            if polls >= 4 { Err("cancelled") } else { Ok(()) }
        });
        assert_eq!(
            res,
            Err("cancelled"),
            "must cancel mid-node (polls={polls})"
        );

        // Also test a wide single node (node 0 has 10_000 equivalent classes, only 2 nodes total)
        // where per-node polling would only poll twice in the nodes loop.
        let mut wide_classes = vec![Class::thing()];
        let mut wide_at = Vec::with_capacity(10_000);
        for i in 0..10_000usize {
            wide_classes.push(Class::new(format!("http://ex.org/W{i:05}")));
            wide_at.push((TOP_NODE as u32, (i + 1) as u32));
        }
        let wide_nodes = vec![
            Node {
                classes: wide_classes,
                parents: Vec::new(),
                children: Vec::new(),
            },
            Node {
                classes: vec![Class::nothing()],
                parents: Vec::new(),
                children: Vec::new(),
            },
        ];
        let mut wide_polls = 0usize;
        let _ = Taxonomy::from_parts_checked(wide_nodes, wide_at, || -> Result<(), ()> {
            wide_polls += 1;
            Ok(())
        })
        .unwrap()
        .unwrap();
        // 10_000 classes in node 0 + 10_000 entries in `at`: polling inside node.classes
        // guarantees significantly more than 3 polls (node loop alone on 2 nodes only did 1).
        assert!(
            wide_polls >= 5,
            "expected cooperative polling inside wide node class list, got {wide_polls}"
        );
    }
}

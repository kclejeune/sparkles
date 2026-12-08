//! Kept property hierarchies and individual types of one classification result
//! (spec F24 and U12, roadmap item 1380).
//!
//! A kept result captures, beside its class taxonomy, the named object and data property
//! hierarchies of the classifier's role table and, for a result of classification with
//! assertions (item 590), the direct named types of each named individual. Both are
//! taken from the saturation that produced the class taxonomy, once, when the result is
//! published, and are never read from the live saturation again. They are immutable
//! afterwards, so every page of one result reads the same answer as the class taxonomy
//! does under the same result pin.
//!
//! Every property subsumption listed is entailed, since the role table closes the told
//! subproperty, equivalence and inverse axioms. The table is that told closure, so a
//! subsumption that only a property's emptiness through an unsatisfiable domain or range,
//! or a chain through a reflexive property, entails can be missing, and the result says
//! so with its `basis`. An individual's types are those of the realization of the same
//! run, reduced to the most specific named classes, with each class named by its
//! equivalence group's representative in the class taxonomy.
//!
//! The properties of a hierarchy are those of the role table that the ontology types
//! as properties of that kind, and every property the ontology declares or types so,
//! so that a property no axiom relates is a root of its own.
//!
//! The capture is bounded and admitted. The saturation's rows are streamed without
//! copies and counted first, a hierarchy of more than [`MAX_PROPERTIES`] properties of
//! one kind or [`MAX_SUPERPROPERTY_ENTRIES`] superproperty entries, or a realization of
//! more than [`MAX_INDIVIDUALS`] individuals or [`MAX_TYPE_ENTRIES`] type entries, is
//! left out and reported as too large, and every buffer is admitted to the caller's
//! memory before it is allocated. The reductions to direct edges count their steps
//! against [`MAX_REDUCTION_STEPS`] and poll the caller's controls, so a part that cannot
//! finish within them is left out too. The bytes kept are the strings of the names and
//! flat index lists, charged to the result's retention like the taxonomy is. That
//! retention is the memory the feature trades for reading the trees without
//! classifying again.

use sparkles_owl::classify::{Saturation, TOP_NODE, Taxonomy, TaxonomyNode};

/// The most properties of one kind whose hierarchy a result keeps.
pub const MAX_PROPERTIES: usize = 100_000;
/// The most named individuals whose types a result keeps.
pub const MAX_INDIVIDUALS: usize = 1_000_000;
/// The most superproperty entries one hierarchy's role table rows may hold.
pub const MAX_SUPERPROPERTY_ENTRIES: usize = 4_000_000;
/// The most type entries the realization's rows may hold.
pub const MAX_TYPE_ENTRIES: usize = 16_000_000;
/// The most steps one part's reduction to direct edges may take.
pub const MAX_REDUCTION_STEPS: usize = 64_000_000;
/// The steps between two polls of the caller's controls.
const POLL_EVERY: usize = 4096;

/// What the result says of one part.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kept {
    /// the part is kept
    Available,
    /// the run gave no answer for it, as for a run without saturated state, a result
    /// reloaded from disk, or a capture that its memory or controls stopped
    Unavailable,
    /// the part passed the bounds of this module and was left out
    TooLarge,
    /// a result of classification without assertions has no individual types
    NotRequested,
}

impl Kept {
    pub fn as_str(self) -> &'static str {
        match self {
            Kept::Available => "available",
            Kept::Unavailable => "unavailable",
            Kept::TooLarge => "tooLarge",
            Kept::NotRequested => "notRequested",
        }
    }
}

/// A walk of property rows, which hands its visit each property, whether it is empty and
/// its named superproperties until the visit returns `false`, and returns whether it was
/// complete.
pub(crate) type PropertyRows<'a> =
    dyn Fn(&mut dyn FnMut(&str, bool, &mut dyn Iterator<Item = &str>) -> bool) -> bool + 'a;

/// A walk of individual rows, which hands its visit each individual and its named types
/// until the visit returns `false`, and returns `None` without a complete realization.
pub(crate) type TypeRows<'a> =
    dyn Fn(&mut dyn FnMut(&str, &mut dyn Iterator<Item = &str>) -> bool) -> Option<bool> + 'a;

/// A walk of names, which hands its visit each name until the visit returns `false`.
pub(crate) type Names<'a> = dyn Fn(&mut dyn FnMut(&str) -> bool) -> bool + 'a;

/// A walk of the object (`true`) or data (`false`) properties.
pub(crate) type Properties<'a> = dyn Fn(bool, &mut dyn FnMut(&str) -> bool) -> bool + 'a;

/// Why a capture stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stop {
    /// the part passed a bound of this module
    TooLarge,
    /// the caller's memory refused a buffer, or its controls stopped the capture
    Unavailable,
}

impl Stop {
    fn kept(self) -> Kept {
        match self {
            Stop::TooLarge => Kept::TooLarge,
            Stop::Unavailable => Kept::Unavailable,
        }
    }
}

/// The caller's memory and controls, and the steps of the part being captured.
pub(crate) struct Meter<'a> {
    /// told the bytes of each buffer before it is allocated; false refuses it
    admit: &'a mut dyn FnMut(usize) -> bool,
    /// false stops the capture, as a cancellation or a deadline does
    check: &'a dyn Fn() -> bool,
    steps: usize,
    max_steps: usize,
}

impl<'a> Meter<'a> {
    pub(crate) fn new(
        admit: &'a mut dyn FnMut(usize) -> bool,
        check: &'a dyn Fn() -> bool,
    ) -> Self {
        Self {
            admit,
            check,
            steps: 0,
            max_steps: MAX_REDUCTION_STEPS,
        }
    }

    /// Starts the steps of the next part.
    fn part(&mut self) {
        self.steps = 0;
    }

    /// Admits a buffer of `bytes` before it is allocated.
    fn alloc(&mut self, bytes: usize) -> Result<(), Stop> {
        if (self.admit)(bytes) {
            Ok(())
        } else {
            Err(Stop::Unavailable)
        }
    }

    /// Counts `n` steps, past the bound a part too large to reduce, and polls the
    /// controls every [`POLL_EVERY`] steps.
    fn step(&mut self, n: usize) -> Result<(), Stop> {
        let before = self.steps;
        self.steps = self.steps.saturating_add(n);
        if self.steps > self.max_steps {
            return Err(Stop::TooLarge);
        }
        if before / POLL_EVERY != self.steps / POLL_EVERY && !(self.check)() {
            return Err(Stop::Unavailable);
        }
        Ok(())
    }
}

fn vec_bytes<T>(n: usize) -> usize {
    n.saturating_mul(size_of::<T>())
}

/// A group of equivalent properties, its direct parents and its direct children.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PropertyGroup {
    /// the properties of the group, by index into [`PropertyTaxonomy::names`], in IRI
    /// order; the first is its representative
    pub properties: Vec<u32>,
    /// the direct parent groups, by index, in representative order
    pub parents: Vec<u32>,
    /// the direct child groups, by index, in representative order
    pub children: Vec<u32>,
}

/// A property hierarchy reduced to equivalence groups and direct edges.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PropertyTaxonomy {
    /// the properties in IRI order
    pub names: Vec<String>,
    /// each property's group, by name index
    pub group: Vec<u32>,
    /// the groups in representative order
    pub groups: Vec<PropertyGroup>,
    /// the groups without a parent, in representative order
    pub roots: Vec<u32>,
    /// the properties the role table puts under the bottom property, by name index, in
    /// order
    pub empty: Vec<u32>,
}

impl PropertyTaxonomy {
    /// The name index of `iri`.
    pub fn index_of(&self, iri: &str) -> Option<u32> {
        self.names
            .binary_search_by(|p| p.as_str().cmp(iri))
            .ok()
            .map(|i| i as u32)
    }

    /// The group of `iri`.
    pub fn group_of(&self, iri: &str) -> Option<u32> {
        self.index_of(iri).map(|i| self.group[i as usize])
    }

    /// The representative of group `g`.
    pub fn representative(&self, g: u32) -> &str {
        &self.names[self.groups[g as usize].properties[0] as usize]
    }

    /// Whether the role table puts the property of name index `i` under the bottom
    /// property.
    pub fn is_empty_property(&self, i: u32) -> bool {
        self.empty.binary_search(&i).is_ok()
    }

    /// The heap bytes the taxonomy holds.
    pub fn bytes(&self) -> usize {
        vec_bytes::<String>(self.names.capacity())
            + self.names.iter().map(String::capacity).sum::<usize>()
            + vec_bytes::<u32>(self.group.capacity())
            + vec_bytes::<PropertyGroup>(self.groups.capacity())
            + self
                .groups
                .iter()
                .map(|g| {
                    vec_bytes::<u32>(
                        g.properties.capacity() + g.parents.capacity() + g.children.capacity(),
                    )
                })
                .sum::<usize>()
            + vec_bytes::<u32>(self.roots.capacity() + self.empty.capacity())
    }

    /// Builds the taxonomy of the rows `rows` visits, each property with whether it is
    /// empty and its named superproperties, keeping the properties `keep` admits and
    /// adding the properties of `declared` that it admits, with every buffer admitted to
    /// `meter` first.
    pub(crate) fn build(
        rows: &PropertyRows<'_>,
        declared: &Names<'_>,
        keep: &dyn Fn(&str) -> bool,
        meter: &mut Meter<'_>,
    ) -> Result<PropertyTaxonomy, Stop> {
        meter.part();
        // 1. count the rows, the entries and the bytes of the names, copying nothing
        let (mut count, mut name_bytes, mut entries, mut empties) =
            (0usize, 0usize, 0usize, 0usize);
        let mut stop = None;
        let finished = rows(&mut |p, empty, up| {
            if !keep(p) {
                return true;
            }
            count += 1;
            name_bytes += p.len();
            empties += usize::from(empty);
            let mut n = 0;
            for q in up {
                n += usize::from(keep(q));
            }
            entries += n;
            if count > MAX_PROPERTIES || entries > MAX_SUPERPROPERTY_ENTRIES {
                stop = Some(Stop::TooLarge);
                return false;
            }
            match meter.step(1 + n) {
                Ok(()) => true,
                Err(e) => {
                    stop = Some(e);
                    false
                }
            }
        });
        let finished = finished
            && declared(&mut |p| {
                if !keep(p) {
                    return true;
                }
                count += 1;
                name_bytes += p.len();
                if count > MAX_PROPERTIES.saturating_mul(2) {
                    stop = Some(Stop::TooLarge);
                    return false;
                }
                meter.step(1).map_err(|e| stop = Some(e)).is_ok()
            });
        if !finished {
            return Err(stop.unwrap_or(Stop::Unavailable));
        }
        // 2. the names, sorted and unique
        meter.alloc(vec_bytes::<String>(count) + name_bytes)?;
        let mut names: Vec<String> = Vec::with_capacity(count);
        rows(&mut |p, _, _| {
            if keep(p) {
                names.push(p.to_string());
            }
            true
        });
        declared(&mut |p| {
            if keep(p) {
                names.push(p.to_string());
            }
            true
        });
        names.sort_unstable();
        names.dedup();
        if names.len() > MAX_PROPERTIES {
            return Err(Stop::TooLarge);
        }
        let n = names.len();
        let index = |p: &str| names.binary_search_by(|x| x.as_str().cmp(p)).ok();
        // 3. each property's superproperties by index, sorted, and the empty ones; a
        // list grows at most to twice what it holds, and to at least four entries
        meter.alloc(
            vec_bytes::<Vec<u32>>(n)
                + vec_bytes::<u32>(
                    entries
                        .saturating_mul(2)
                        .saturating_add(count.saturating_mul(4)),
                )
                + vec_bytes::<u32>(empties),
        )?;
        let mut sup: Vec<Vec<u32>> = vec![Vec::new(); n];
        let mut empty: Vec<u32> = Vec::with_capacity(empties);
        rows(&mut |p, is_empty, up| {
            if !keep(p) {
                return true;
            }
            let Some(i) = index(p) else {
                return true;
            };
            if is_empty {
                empty.push(i as u32);
            }
            sup[i].extend(up.filter(|q| keep(q)).filter_map(&index).map(|j| j as u32));
            true
        });
        for s in &mut sup {
            meter.step(s.len().max(1))?;
            s.sort_unstable();
            s.dedup();
        }
        empty.sort_unstable();
        empty.dedup();
        let holds = |a: usize, b: u32| sup[a].binary_search(&b).is_ok();
        // 4. equivalence groups: a property's representative is the least property that
        // is under it and above it
        meter.alloc(vec_bytes::<u32>(n).saturating_mul(2))?;
        let mut rep: Vec<u32> = Vec::with_capacity(n);
        for (i, ups) in sup.iter().enumerate() {
            meter.step(ups.len().max(1))?;
            let mut least = i as u32;
            for &j in ups {
                if j < least && holds(j as usize, i as u32) {
                    least = j;
                }
            }
            rep.push(least);
        }
        // a representative is never above its property, so one pass in order makes every
        // property name its group's least member, also where a row is not closed
        for i in 0..n {
            rep[i] = rep[rep[i] as usize];
        }
        let mut group: Vec<u32> = vec![u32::MAX; n];
        let mut groups_count = 0u32;
        for (i, &r) in rep.iter().enumerate() {
            group[i] = if r == i as u32 {
                groups_count += 1;
                groups_count - 1
            } else {
                group[r as usize]
            };
        }
        let g_count = groups_count as usize;
        // the group sizes here and, below, the representatives, the two marks, the
        // supergroups of one group, the children counts and the parent lists
        meter
            .alloc(vec_bytes::<u32>(g_count).saturating_mul(6) + vec_bytes::<Vec<u32>>(g_count))?;
        let mut sizes: Vec<u32> = vec![0; g_count];
        for &g in &group {
            sizes[g as usize] += 1;
        }
        meter.alloc(vec_bytes::<PropertyGroup>(g_count) + vec_bytes::<u32>(n))?;
        let mut groups: Vec<PropertyGroup> = sizes
            .iter()
            .map(|&k| PropertyGroup {
                properties: Vec::with_capacity(k as usize),
                ..PropertyGroup::default()
            })
            .collect();
        for (i, &g) in group.iter().enumerate() {
            groups[g as usize].properties.push(i as u32);
        }
        // 5. direct parents: the strict supergroups visited closest first, a nearer
        // supergroup having more superproperties than one above it, each accepted one
        // marking the supergroups above it, which are then not direct
        drop(sizes);
        let reps: Vec<u32> = groups.iter().map(|g| g.properties[0]).collect();
        let mut seen: Vec<u32> = vec![u32::MAX; g_count];
        let mut marked: Vec<u32> = vec![u32::MAX; g_count];
        let mut above: Vec<u32> = Vec::with_capacity(g_count);
        let mut parents: Vec<Vec<u32>> = vec![Vec::new(); g_count];
        let mut parent_total = 0usize;
        for g in 0..g_count {
            let r = reps[g] as usize;
            above.clear();
            meter.step(sup[r].len().max(1))?;
            for &j in &sup[r] {
                let h = group[j as usize];
                if h as usize != g && seen[h as usize] != g as u32 {
                    seen[h as usize] = g as u32;
                    above.push(h);
                }
            }
            above.sort_unstable_by_key(|&h| {
                (std::cmp::Reverse(sup[reps[h as usize] as usize].len()), h)
            });
            let mut direct: Vec<u32> = Vec::new();
            for &h in &above {
                meter.step(1)?;
                if marked[h as usize] == g as u32 {
                    continue;
                }
                let hr = reps[h as usize] as usize;
                meter.step(sup[hr].len())?;
                for &k in &sup[hr] {
                    marked[group[k as usize] as usize] = g as u32;
                }
                if direct.len() == direct.capacity() {
                    meter.alloc(vec_bytes::<u32>(direct.capacity().max(4)))?;
                    direct.reserve(direct.capacity().max(4));
                }
                direct.push(h);
            }
            direct.sort_unstable();
            parent_total += direct.len();
            parents[g] = direct;
        }
        drop(above);
        drop(marked);
        drop(seen);
        // 6. the kept lists, exactly sized
        let mut children_count: Vec<u32> = vec![0; g_count];
        for ps in &parents {
            for &h in ps {
                children_count[h as usize] += 1;
            }
        }
        let roots_count = parents.iter().filter(|ps| ps.is_empty()).count();
        meter.alloc(vec_bytes::<u32>(
            parent_total.saturating_mul(2) + roots_count,
        ))?;
        for (g, ps) in parents.into_iter().enumerate() {
            groups[g].parents = ps.as_slice().to_vec();
            groups[g].children = Vec::with_capacity(children_count[g] as usize);
        }
        for g in 0..g_count {
            for k in 0..groups[g].parents.len() {
                let h = groups[g].parents[k] as usize;
                groups[h].children.push(g as u32);
            }
        }
        let mut roots = Vec::with_capacity(roots_count);
        roots.extend((0..g_count as u32).filter(|&g| groups[g as usize].parents.is_empty()));
        drop(rep);
        Ok(PropertyTaxonomy {
            names,
            group,
            groups,
            roots,
            empty,
        })
    }
}

/// The class taxonomy node an individual's direct type stands for, named by
/// [`type_name`]: every node but the top node, and the top node only when a named class
/// is equivalent to `owl:Thing`.
pub fn type_name(node: &TaxonomyNode) -> Option<&sparkles_owl::Class> {
    node.classes.iter().find(|c| {
        !matches!(
            c.as_str(),
            sparkles_owl::vocab::OWL_THING | sparkles_owl::vocab::OWL_NOTHING
        )
    })
}

/// The named individuals of a result with their direct named types.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IndividualTypes {
    /// the individuals in IRI order
    pub individuals: Vec<String>,
    /// individual `i`'s direct types are `types[offsets[i]..offsets[i + 1]]`
    pub offsets: Vec<u32>,
    /// the class taxonomy nodes of the direct types, ascending per individual; the
    /// result's taxonomy names each with [`type_name`]
    pub types: Vec<u32>,
    /// each direct type's node with an individual of it, by index, in order, for the
    /// members of a class
    pub members: Vec<(u32, u32)>,
}

impl IndividualTypes {
    /// The heap bytes the types hold.
    pub fn bytes(&self) -> usize {
        vec_bytes::<String>(self.individuals.capacity())
            + self.individuals.iter().map(String::capacity).sum::<usize>()
            + vec_bytes::<u32>(self.offsets.capacity() + self.types.capacity())
            + vec_bytes::<(u32, u32)>(self.members.capacity())
    }

    /// The taxonomy nodes of the direct types of `iri`.
    pub fn types_of(&self, iri: &str) -> Option<&[u32]> {
        let i = self
            .individuals
            .binary_search_by(|x| x.as_str().cmp(iri))
            .ok()?;
        Some(&self.types[self.offsets[i] as usize..self.offsets[i + 1] as usize])
    }

    /// The range of [`members`](Self::members) whose type is the taxonomy node `node`.
    pub fn members_of(&self, node: usize) -> &[(u32, u32)] {
        let node = node as u32;
        let start = self.members.partition_point(|(c, _)| *c < node);
        let end = self.members.partition_point(|(c, _)| *c <= node);
        &self.members[start..end]
    }

    /// Builds the direct types of the rows `rows` visits, each individual with its named
    /// types, reduced against `taxonomy`, with every buffer admitted to `meter` first.
    pub(crate) fn build(
        rows: &TypeRows<'_>,
        taxonomy: &Taxonomy,
        meter: &mut Meter<'_>,
    ) -> Result<IndividualTypes, Stop> {
        meter.part();
        let nodes = taxonomy.nodes().len();
        let node_of = |c: &str| {
            taxonomy
                .node_of_iri(c)
                .filter(|&n| n != sparkles_owl::classify::BOTTOM_NODE)
        };
        // 1. count the rows and their entries, copying nothing
        let (mut count, mut name_bytes, mut entries) = (0usize, 0usize, 0usize);
        let mut stop = None;
        let visited = rows(&mut |i, types| {
            count += 1;
            name_bytes += i.len();
            let n = types.count();
            entries += n;
            if count > MAX_INDIVIDUALS || entries > MAX_TYPE_ENTRIES {
                stop = Some(Stop::TooLarge);
                return false;
            }
            meter.step(1 + n).map_err(|e| stop = Some(e)).is_ok()
        });
        if visited.is_none() {
            return Err(stop.unwrap_or(Stop::Unavailable));
        }
        // 2. the individuals, sorted and unique
        meter.alloc(vec_bytes::<String>(count) + name_bytes)?;
        let mut individuals: Vec<String> = Vec::with_capacity(count);
        rows(&mut |i, _| {
            individuals.push(i.to_string());
            true
        });
        individuals.sort_unstable();
        individuals.dedup();
        let n = individuals.len();
        // 3. each individual's type nodes, the rows of one individual's names joined;
        // a list grows at most to twice what it holds, and to at least four entries
        meter.alloc(
            vec_bytes::<Vec<u32>>(n)
                + vec_bytes::<u32>(
                    entries
                        .saturating_mul(2)
                        .saturating_add(count.saturating_mul(4)),
                ),
        )?;
        let mut all: Vec<Vec<u32>> = vec![Vec::new(); n];
        rows(&mut |i, types| {
            if let Ok(k) = individuals.binary_search_by(|x| x.as_str().cmp(i)) {
                all[k].extend(types.filter_map(&node_of).map(|n| n as u32));
            }
            true
        });
        // 4. the direct types: a type is direct when no other type of the individual is
        // under it, found by marking the ancestors of each type once
        meter.alloc(vec_bytes::<u32>(nodes).saturating_mul(2))?;
        let mut marked: Vec<u32> = vec![u32::MAX; nodes];
        let mut stack: Vec<u32> = Vec::with_capacity(nodes);
        let mut direct_total = 0usize;
        for (k, ts) in all.iter_mut().enumerate() {
            ts.sort_unstable();
            ts.dedup();
            let stamp = k as u32;
            for &t in ts.iter() {
                stack.clear();
                stack.extend(taxonomy.node(t as usize).parents.iter().map(|&p| p as u32));
                while let Some(a) = stack.pop() {
                    meter.step(1)?;
                    if marked[a as usize] == stamp {
                        continue;
                    }
                    marked[a as usize] = stamp;
                    let ps = &taxonomy.node(a as usize).parents;
                    if stack.len() + ps.len() > stack.capacity() {
                        meter.alloc(vec_bytes::<u32>(stack.capacity().max(ps.len())))?;
                    }
                    stack.extend(ps.iter().map(|&p| p as u32));
                }
            }
            // the top node is a type only for a named class equivalent to owl:Thing
            ts.retain(|&t| {
                marked[t as usize] != stamp
                    && (t as usize != TOP_NODE || type_name(taxonomy.node(TOP_NODE)).is_some())
            });
            direct_total += ts.len();
        }
        drop(stack);
        drop(marked);
        // 5. the kept lists, exactly sized
        meter.alloc(
            vec_bytes::<u32>(n + 1 + direct_total) + vec_bytes::<(u32, u32)>(direct_total),
        )?;
        let mut offsets: Vec<u32> = Vec::with_capacity(n + 1);
        let mut types: Vec<u32> = Vec::with_capacity(direct_total);
        offsets.push(0);
        for ts in &all {
            types.extend_from_slice(ts);
            offsets.push(types.len() as u32);
        }
        drop(all);
        let mut members: Vec<(u32, u32)> = Vec::with_capacity(direct_total);
        for i in 0..n {
            for &t in &types[offsets[i] as usize..offsets[i + 1] as usize] {
                members.push((t, i as u32));
            }
        }
        meter.step(members.len())?;
        members.sort_unstable();
        Ok(IndividualTypes {
            individuals,
            offsets,
            types,
            members,
        })
    }
}

/// The property hierarchies and individual types one kept result holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeptEntailments {
    pub object: Option<PropertyTaxonomy>,
    pub data: Option<PropertyTaxonomy>,
    pub individuals: Option<IndividualTypes>,
    pub object_kept: Kept,
    pub data_kept: Kept,
    pub individuals_kept: Kept,
}

impl Default for KeptEntailments {
    fn default() -> Self {
        Self::unavailable(false)
    }
}

/// The signature a capture keeps: which IRIs the ontology types as object and as data
/// properties, and a visit of each property it declares or types so.
pub(crate) struct Signature<'a> {
    pub is_object: &'a dyn Fn(&str) -> bool,
    pub is_data: &'a dyn Fn(&str) -> bool,
    pub properties: &'a Properties<'a>,
}

impl KeptEntailments {
    /// A result whose run left no saturated state to read.
    pub fn unavailable(assertions: bool) -> Self {
        Self {
            object: None,
            data: None,
            individuals: None,
            object_kept: Kept::Unavailable,
            data_kept: Kept::Unavailable,
            individuals_kept: if assertions {
                Kept::Unavailable
            } else {
                Kept::NotRequested
            },
        }
    }

    /// The status of the part that a property hierarchy or individual part reads.
    pub fn status(&self, object: Option<bool>) -> Kept {
        match object {
            Some(true) => self.object_kept,
            Some(false) => self.data_kept,
            None => self.individuals_kept,
        }
    }

    /// Captures the entailments of the run of `saturation` that produced `taxonomy`,
    /// keeping the properties of `signature` and, when `assertions`, the individual
    /// types, with every buffer admitted to `meter` before it is allocated. A part that
    /// a bound, the memory or the controls stop is left out with its status.
    pub(crate) fn capture(
        saturation: &Saturation,
        taxonomy: &Taxonomy,
        assertions: bool,
        signature: &Signature<'_>,
        meter: &mut Meter<'_>,
    ) -> Self {
        let mut out = Self::unavailable(assertions);
        for object in [true, false] {
            let keep = if object {
                signature.is_object
            } else {
                signature.is_data
            };
            let saturated = std::cell::Cell::new(true);
            let built = PropertyTaxonomy::build(
                &|visit| {
                    let done = saturation.visit_property_hierarchy(object, visit);
                    if done.is_none() {
                        saturated.set(false);
                    }
                    done.unwrap_or(false)
                },
                &|visit| (signature.properties)(object, visit),
                keep,
                meter,
            );
            let (t, kept) = match built {
                Ok(t) => (Some(t), Kept::Available),
                Err(_) if !saturated.get() => (None, Kept::Unavailable),
                Err(e) => (None, e.kept()),
            };
            if object {
                (out.object, out.object_kept) = (t, kept);
            } else {
                (out.data, out.data_kept) = (t, kept);
            }
        }
        if assertions {
            match IndividualTypes::build(
                &|visit| {
                    saturation
                        .visit_realization(visit)
                        .map(|r| r.is_some())
                        .filter(|&f| f)
                },
                taxonomy,
                meter,
            ) {
                Ok(t) => (out.individuals, out.individuals_kept) = (Some(t), Kept::Available),
                Err(e) => out.individuals_kept = e.kept(),
            }
        }
        out
    }

    /// The heap bytes the result keeps for these entailments.
    pub fn bytes(&self) -> usize {
        self.object.as_ref().map_or(0, PropertyTaxonomy::bytes)
            + self.data.as_ref().map_or(0, PropertyTaxonomy::bytes)
            + self.individuals.as_ref().map_or(0, IndividualTypes::bytes)
    }

    /// The taxonomy of `kind`, `object` or `data`.
    pub fn properties(&self, object: bool) -> Option<&PropertyTaxonomy> {
        if object {
            self.object.as_ref()
        } else {
            self.data.as_ref()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Row<'a> = (&'a str, &'a [&'a str]);

    /// Builds a taxonomy of `rows` and `declared` under `keep`, with an admission that
    /// records each buffer and refuses past `limit`, and at most `steps` steps.
    fn build_with(
        rows: &[Row<'_>],
        empty: &[&str],
        declared: &[&str],
        keep: &dyn Fn(&str) -> bool,
        limit: usize,
        steps: usize,
        check: &dyn Fn() -> bool,
    ) -> (Result<PropertyTaxonomy, Stop>, usize) {
        let visit_rows =
            |visit: &mut dyn FnMut(&str, bool, &mut dyn Iterator<Item = &str>) -> bool| {
                rows.iter()
                    .all(|(p, s)| visit(p, empty.contains(p), &mut s.iter().copied()))
            };
        let visit_declared =
            |visit: &mut dyn FnMut(&str) -> bool| declared.iter().all(|p| visit(p));
        let mut admitted = 0usize;
        let mut admit = |bytes: usize| {
            admitted += bytes;
            admitted <= limit
        };
        let mut meter = Meter::new(&mut admit, check);
        meter.max_steps = steps;
        let t = PropertyTaxonomy::build(&visit_rows, &visit_declared, keep, &mut meter);
        (t, admitted)
    }

    fn build(rows: &[Row<'_>], declared: &[&str], keep: &dyn Fn(&str) -> bool) -> PropertyTaxonomy {
        build_with(
            rows,
            &[],
            declared,
            keep,
            usize::MAX,
            MAX_REDUCTION_STEPS,
            &|| true,
        )
        .0
        .unwrap()
    }

    fn roots(t: &PropertyTaxonomy) -> Vec<&str> {
        t.roots.iter().map(|&r| t.representative(r)).collect()
    }

    #[test]
    fn groups_equivalent_properties_and_reduces_edges() {
        // a ⊑ b ⊑ c, b ≡ b2, d stands alone
        let t = build(
            &[
                ("a", &["b", "b2", "c"]),
                ("b", &["b2", "c"]),
                ("b2", &["b", "c"]),
                ("c", &[]),
                ("d", &[]),
            ],
            &[],
            &|_| true,
        );
        let g = |p: &str| t.group_of(p).unwrap() as usize;
        assert_eq!(g("b"), g("b2"));
        assert_eq!(t.groups[g("b")].properties.len(), 2);
        assert_eq!(t.representative(g("b") as u32), "b");
        assert_eq!(t.groups[g("a")].parents, [g("b") as u32]);
        assert_eq!(t.groups[g("b")].parents, [g("c") as u32]);
        assert_eq!(t.groups[g("c")].children, [g("b") as u32]);
        assert_eq!(roots(&t), ["c", "d"]);
    }

    #[test]
    fn keeps_only_admitted_properties() {
        let t = build(&[("a", &["x", "b"]), ("x", &[]), ("b", &[])], &[], &|p| {
            p != "x"
        });
        assert!(t.group_of("x").is_none());
        assert!(t.empty.is_empty());
        let a = t.group_of("a").unwrap() as usize;
        assert_eq!(t.groups[a].parents.len(), 1);
    }

    #[test]
    fn declared_properties_without_axioms_are_roots() {
        // `lone` is declared and in no row of the role table; `hidden` is not of the kind
        let t = build(
            &[("a", &["b"]), ("b", &[])],
            &["lone", "b", "hidden"],
            &|p| p != "hidden",
        );
        assert_eq!(t.names, ["a", "b", "lone"]);
        assert_eq!(roots(&t), ["b", "lone"]);
        assert!(
            t.groups[t.group_of("lone").unwrap() as usize]
                .parents
                .is_empty()
        );
    }

    #[test]
    fn a_long_chain_reduces_to_direct_parents_within_its_admission() {
        // p0 ⊑ p1 ⊑ ... ⊑ p(n-1), each row listing its whole closed set of superproperties
        let n = 400;
        let names: Vec<String> = (0..n).map(|i| format!("p{i:04}")).collect();
        let sups: Vec<Vec<&str>> = (0..n)
            .map(|i| names[i + 1..].iter().map(String::as_str).collect())
            .collect();
        let rows: Vec<Row<'_>> = (0..n)
            .map(|i| (names[i].as_str(), sups[i].as_slice()))
            .collect();
        let (t, admitted) = build_with(
            &rows,
            &[],
            &[],
            &|_| true,
            usize::MAX,
            MAX_REDUCTION_STEPS,
            &|| true,
        );
        let t = t.unwrap();
        for i in 0..n - 1 {
            let g = t.group_of(&names[i]).unwrap() as usize;
            assert_eq!(t.groups[g].parents, [t.group_of(&names[i + 1]).unwrap()]);
        }
        assert_eq!(roots(&t), [names[n - 1].as_str()]);
        // everything kept was admitted first
        assert!(admitted >= t.bytes(), "{admitted} < {}", t.bytes());
        // the same chain past a step bound is too large, and its controls stop it
        let (small, _) = build_with(&rows, &[], &[], &|_| true, usize::MAX, 1000, &|| true);
        assert_eq!(small, Err(Stop::TooLarge));
        let (stopped, _) = build_with(
            &rows,
            &[],
            &[],
            &|_| true,
            usize::MAX,
            MAX_REDUCTION_STEPS,
            &|| false,
        );
        assert_eq!(stopped, Err(Stop::Unavailable));
        // and a refused buffer leaves it out before it is allocated
        let (refused, admitted) = build_with(
            &rows,
            &[],
            &[],
            &|_| true,
            1024,
            MAX_REDUCTION_STEPS,
            &|| true,
        );
        assert_eq!(refused, Err(Stop::Unavailable));
        assert!(admitted > 1024);
    }

    /// A taxonomy of the chain `C000 ⊑ C001 ⊑ ... ⊑ C(k-1)` under `owl:Thing`, where
    /// class `Ci` is node `2 + i`.
    fn chain_taxonomy(k: usize) -> Taxonomy {
        use sparkles_owl::Class;
        let mut nodes = vec![
            TaxonomyNode {
                classes: vec![Class::thing()],
                parents: Vec::new(),
                children: vec![2 + k - 1],
            },
            TaxonomyNode {
                classes: vec![Class::nothing()],
                parents: Vec::new(),
                children: Vec::new(),
            },
        ];
        for i in 0..k {
            nodes.push(TaxonomyNode {
                classes: vec![Class::new(format!("http://ex.org/C{i:03}"))],
                parents: vec![if i + 1 < k { 2 + i + 1 } else { TOP_NODE }],
                children: if i == 0 { Vec::new() } else { vec![2 + i - 1] },
            });
        }
        let at = (0..k).map(|i| (2 + i as u32, 0)).collect();
        Taxonomy::from_parts_checked(nodes, at, || Ok::<(), ()>(()))
            .unwrap()
            .unwrap()
    }

    /// Builds the types of `rows` against `taxonomy`, with an admission that records each
    /// buffer and refuses past `limit`, and at most `steps` steps.
    fn types_with(
        rows: &[(String, Vec<String>)],
        taxonomy: &Taxonomy,
        limit: usize,
        steps: usize,
        check: &dyn Fn() -> bool,
    ) -> (Result<IndividualTypes, Stop>, usize) {
        let visit_rows = |visit: &mut dyn FnMut(&str, &mut dyn Iterator<Item = &str>) -> bool| {
            Some(
                rows.iter()
                    .all(|(i, ts)| visit(i, &mut ts.iter().map(String::as_str))),
            )
        };
        let mut admitted = 0usize;
        let mut admit = |bytes: usize| {
            admitted += bytes;
            admitted <= limit
        };
        let mut meter = Meter::new(&mut admit, check);
        meter.max_steps = steps;
        let t = IndividualTypes::build(&visit_rows, taxonomy, &mut meter);
        (t, admitted)
    }

    #[test]
    fn individual_types_reduce_to_direct_types_within_their_admission() {
        // each individual lists its whole closed set of types up the chain
        let k = 60;
        let taxonomy = chain_taxonomy(k);
        let rows: Vec<(String, Vec<String>)> = (0..300)
            .map(|j| {
                let types = (j % k..k)
                    .map(|i| format!("http://ex.org/C{i:03}"))
                    .collect();
                (format!("http://ex.org/i{j:04}"), types)
            })
            .collect();
        let (t, admitted) = types_with(&rows, &taxonomy, usize::MAX, MAX_REDUCTION_STEPS, &|| true);
        let t = t.unwrap();
        for (j, (i, _)) in rows.iter().enumerate() {
            assert_eq!(t.types_of(i).unwrap(), [(2 + j % k) as u32], "{i}");
        }
        assert_eq!(t.members_of(2).len(), 300 / k);
        // everything kept was admitted first
        assert!(admitted >= t.bytes(), "{admitted} < {}", t.bytes());
        // the same rows past a step bound are too large, and their controls stop them
        let (small, _) = types_with(&rows, &taxonomy, usize::MAX, 1000, &|| true);
        assert_eq!(small.err(), Some(Stop::TooLarge));
        let (stopped, _) = types_with(&rows, &taxonomy, usize::MAX, MAX_REDUCTION_STEPS, &|| false);
        assert_eq!(stopped.err(), Some(Stop::Unavailable));
        // and a refused buffer leaves them out before it is allocated
        let (refused, admitted) = types_with(&rows, &taxonomy, 1024, MAX_REDUCTION_STEPS, &|| true);
        assert_eq!(refused.err(), Some(Stop::Unavailable));
        assert!(admitted > 1024);
    }

    #[test]
    fn empty_properties_are_listed_by_index() {
        let (t, _) = build_with(
            &[("a", &[]), ("b", &[])],
            &["b"],
            &[],
            &|_| true,
            usize::MAX,
            MAX_REDUCTION_STEPS,
            &|| true,
        );
        let t = t.unwrap();
        assert!(!t.is_empty_property(t.index_of("a").unwrap()));
        assert!(t.is_empty_property(t.index_of("b").unwrap()));
    }
}

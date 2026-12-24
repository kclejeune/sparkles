//! Cold definition projection and detached-ABox certificate planner.
//!
//! Splits an ontology into:
//! 1. An optional checked set of detached existential ABox assertions `(∃p.F)(a)`
//!    certified by role isolation and an explicit 2-element full-model check.
//! 2. An acyclic positive definition DAG (`A ≡ E` over intersections, unions, and
//!    existential restrictions) outside the dependency closure of the remaining
//!    terminology.
//! 3. A smaller core ontology classified completely (or via an existing bounds
//!    certificate).
//!
//! Projected definitions are recovered without a Cartesian product of probe runs:
//! - Target intersections intersect their component target columns.
//! - Source unions intersect their component source rows.
//! - Remaining target and source probes run in batches (partitioning only on memory
//!   refusal), reusing a bottom-locality module for each source block and simplifying
//!   positive target expressions by replacing foreign classes and roles with `⊥`.
//! - Final equivalence classes, direct parents, and realizations are assembled once
//!   over the original signature using the budgeted closed-row taxonomy builder.

use super::certified::{Session, admit, drop_near_repeats, sort};
use super::*;
use crate::transform::{Meter, Stopped, bottom_module_iris_refs};
use crate::vocab;
use AxiomKind as K;
use ClassExpression as C;
use ObjectPropertyExpression as OPE;
use std::collections::VecDeque;
use std::sync::atomic::AtomicBool;

pub(super) mod named;
mod reconstruct;

const PROJ_PREFIX: &str = "urn:sparkles:defproj:";

/// A probe batch is a conservative extension. Interpret target names by
/// their definitions and source names as empty. The core's own answers
/// have already been recorded. Only these columns or rows are consumed.
#[derive(Clone, Copy)]
pub(super) enum Probes {
    Target,
    Source,
    Joint,
}

impl Probes {
    pub(super) fn required(self, classes: &[Class]) -> bool {
        let kind = match self {
            Self::Target => "R:",
            Self::Source => "L:",
            Self::Joint => {
                return classes.iter().any(|c| proxy_id(c, "L:").is_none());
            }
        };
        classes.iter().any(|c| {
            c.as_str()
                .strip_prefix(PROJ_PREFIX)
                .is_some_and(|suffix| suffix.starts_with(kind))
        })
    }
}
/// The projection prefix is reserved by the plan's signature check.
pub(super) fn proxy_id(c: &Class, direction: &str) -> Option<u32> {
    c.as_str()
        .strip_prefix(PROJ_PREFIX)?
        .strip_prefix(direction)?
        .parse()
        .ok()
}

const MIN_PROJECTED_DEFS: usize = 256;
const MIN_DETACHED_ASSERTIONS: usize = 256;
const MAX_EXPR_NODES: usize = 256;
const POLL_STEP: usize = 128;

fn mem_err(limits: &Limits) -> Error {
    Error::Memory {
        limit: limits.max_memory.unwrap_or(usize::MAX),
        used: usize::MAX,
    }
}

#[inline]
fn decimal_len(mut n: u32) -> usize {
    let mut digits = 1usize;
    while n >= 10 {
        n /= 10;
        digits += 1;
    }
    digits
}

/// RAII scope that automatically settles `meter` back to `mark` on early return or error,
/// preventing leaked reservations when a phase declines or aborts.
struct MeterScope<'a, 'm> {
    meter: &'a Meter<'m>,
    mark: usize,
    active: bool,
}

impl<'a, 'm> MeterScope<'a, 'm> {
    fn new(meter: &'a Meter<'m>) -> Self {
        Self {
            meter,
            mark: meter.mark(),
            active: true,
        }
    }

    fn settle(mut self, dropped: usize, kept: usize) {
        self.active = false;
        self.meter.settle(self.mark, dropped, kept);
    }
}

impl Drop for MeterScope<'_, '_> {
    fn drop(&mut self) {
        if self.active {
            self.meter.settle(self.mark, 0, 0);
        }
    }
}

/// RAII guard for a fixed byte charge on `meter` that releases the charge on drop.
struct MeterGuard<'a, 'm> {
    meter: &'a Meter<'m>,
    bytes: usize,
}

impl<'a, 'm> MeterGuard<'a, 'm> {
    fn admit(meter: &'a Meter<'m>, bytes: usize) -> Option<Self> {
        if !meter.grow(bytes) {
            return None;
        }
        Some(Self { meter, bytes })
    }

    fn bytes(&self) -> usize {
        self.bytes
    }

    fn shrink(&mut self, new_bytes: usize) {
        if new_bytes < self.bytes {
            let released = self.bytes - new_bytes;
            self.bytes = new_bytes;
            self.meter.free(released);
        }
    }
}

impl Drop for MeterGuard<'_, '_> {
    fn drop(&mut self) {
        if self.bytes > 0 {
            self.meter.free(self.bytes);
            self.bytes = 0;
        }
    }
}

/// Local `Vec<u32>` whose buffer capacity is tracked on `meter` and automatically freed
/// when dropped (unless moved out via [`TrackedU32Vec::into_inner`]).
struct TrackedU32Vec<'a, 'm> {
    vec: Vec<u32>,
    meter: &'a Meter<'m>,
}

impl<'a, 'm> TrackedU32Vec<'a, 'm> {
    fn new(meter: &'a Meter<'m>) -> Self {
        Self {
            vec: Vec::new(),
            meter,
        }
    }

    fn push(&mut self, x: u32, limits: &Limits) -> Result<(), Error> {
        admit(self.meter.push(&mut self.vec, x), limits)
    }

    fn extend_from_slice(&mut self, slice: &[u32], limits: &Limits) -> Result<(), Error> {
        extend_slice_admitted(self.meter, &mut self.vec, slice, limits)
    }

    fn sort_dedup(&mut self) {
        self.vec.sort_unstable();
        self.vec.dedup();
    }

    fn len(&self) -> usize {
        self.vec.len()
    }

    fn first(&self) -> u32 {
        self.vec[0]
    }

    fn into_inner(mut self) -> (Vec<u32>, usize) {
        let v = std::mem::take(&mut self.vec);
        let bytes = vec_bytes(&v);
        (v, bytes)
    }
}

impl Drop for TrackedU32Vec<'_, '_> {
    fn drop(&mut self) {
        let bytes = vec_bytes(&self.vec);
        self.vec = Vec::new();
        self.meter.free(bytes);
    }
}

fn extend_slice_admitted<T: Copy>(
    meter: &Meter<'_>,
    v: &mut Vec<T>,
    slice: &[T],
    limits: &Limits,
) -> Result<(), Error> {
    if !slice.is_empty() {
        admit(meter.reserve(v, slice.len()), limits)?;
        v.extend_from_slice(slice);
    }
    Ok(())
}

fn vec_filled_admitted<T: Clone>(
    meter: &Meter<'_>,
    len: usize,
    val: T,
    limits: &Limits,
) -> Result<Vec<T>, Error> {
    let mut v = Vec::new();
    if len > 0 {
        admit(meter.resize_vec(&mut v, len, val), limits)?;
    }
    Ok(v)
}

fn vec_with_cap_admitted<T>(
    meter: &Meter<'_>,
    cap: usize,
    limits: &Limits,
) -> Result<Vec<T>, Error> {
    let mut v = Vec::new();
    if cap > 0 {
        admit(meter.reserve(&mut v, cap), limits)?;
    }
    Ok(v)
}

fn hash_map_with_cap_admitted<K, V>(
    meter: &Meter<'_>,
    cap: usize,
    limits: &Limits,
) -> Result<(FxHashMap<K, V>, usize), Error> {
    if cap == 0 {
        return Ok((FxHashMap::default(), 0));
    }
    let bytes = dl_clause::checked_hash_table_bytes(cap, std::mem::size_of::<(K, V)>())
        .ok_or_else(|| mem_err(limits))?;
    admit(meter.grow(bytes), limits)?;
    let map = FxHashMap::with_capacity_and_hasher(cap, Default::default());
    let actual = dl_clause::checked_hash_table_bytes(map.capacity(), std::mem::size_of::<(K, V)>())
        .ok_or_else(|| mem_err(limits))?;
    if actual > bytes {
        admit(meter.grow(actual - bytes), limits)?;
    } else if bytes > actual {
        meter.free(bytes - actual);
    }
    Ok((map, actual))
}

fn hash_map_insert_admitted<K: Eq + std::hash::Hash, V>(
    meter: &Meter<'_>,
    map: &mut FxHashMap<K, V>,
    table_bytes: &mut usize,
    key: K,
    val: V,
    limits: &Limits,
) -> Result<Option<V>, Error> {
    if map.len() == map.capacity() && !map.contains_key(&key) {
        let next = dl_clause::next_hash_table_bytes(map.capacity(), std::mem::size_of::<(K, V)>())
            .ok_or_else(|| mem_err(limits))?;
        // Pre-admit simultaneous old + new table overlap during rehash.
        admit(meter.grow(next), limits)?;
        let old_bytes = *table_bytes;
        let prev = map.insert(key, val);
        let actual =
            dl_clause::checked_hash_table_bytes(map.capacity(), std::mem::size_of::<(K, V)>())
                .ok_or_else(|| mem_err(limits))?;
        meter.free(old_bytes);
        if actual > next {
            admit(meter.grow(actual - next), limits)?;
        } else if next > actual {
            meter.free(next - actual);
        }
        *table_bytes = actual;
        Ok(prev)
    } else {
        Ok(map.insert(key, val))
    }
}

fn hash_set_insert_admitted<K: Eq + std::hash::Hash>(
    meter: &Meter<'_>,
    set: &mut FxHashSet<K>,
    table_bytes: &mut usize,
    key: K,
    limits: &Limits,
) -> Result<bool, Error> {
    if set.contains(&key) {
        return Ok(false);
    }
    if set.len() == set.capacity() {
        let next = dl_clause::next_hash_table_bytes(set.capacity(), std::mem::size_of::<K>())
            .ok_or_else(|| mem_err(limits))?;
        // Pre-admit simultaneous old + new table overlap during rehash.
        admit(meter.grow(next), limits)?;
        let old_bytes = *table_bytes;
        let inserted = set.insert(key);
        let actual = dl_clause::checked_hash_table_bytes(set.capacity(), std::mem::size_of::<K>())
            .ok_or_else(|| mem_err(limits))?;
        meter.free(old_bytes);
        if actual > next {
            admit(meter.grow(actual - next), limits)?;
        } else if next > actual {
            meter.free(next - actual);
        }
        *table_bytes = actual;
        Ok(inserted)
    } else {
        Ok(set.insert(key))
    }
}

fn walk_descendants_checked(
    tax: &Taxonomy,
    node: usize,
    meter: &Meter<'_>,
    limits: &Limits,
) -> Result<Option<Vec<usize>>, Error> {
    let scope = MeterScope::new(meter);
    let mut refused = false;
    let res = tax.descendants_checked(
        node,
        || poll(limits),
        |bytes| {
            let b = usize::try_from(bytes).unwrap_or(usize::MAX);
            if !meter.grow(b) {
                refused = true;
                return Err(mem_err(limits));
            }
            Ok(())
        },
    );
    match res {
        Ok(v) => {
            let kept = vec_bytes(&v);
            scope.settle(0, kept);
            Ok(Some(v))
        }
        Err(Error::Memory { .. }) if refused => Ok(None),
        Err(e) => Err(e),
    }
}

fn walk_ancestors_checked(
    tax: &Taxonomy,
    node: usize,
    meter: &Meter<'_>,
    limits: &Limits,
) -> Result<Option<Vec<usize>>, Error> {
    let scope = MeterScope::new(meter);
    let mut refused = false;
    let res = tax.ancestors_checked(
        node,
        || poll(limits),
        |bytes| {
            let b = usize::try_from(bytes).unwrap_or(usize::MAX);
            if !meter.grow(b) {
                refused = true;
                return Err(mem_err(limits));
            }
            Ok(())
        },
    );
    match res {
        Ok(v) => {
            let kept = vec_bytes(&v);
            scope.settle(0, kept);
            Ok(Some(v))
        }
        Err(Error::Memory { .. }) if refused => Ok(None),
        Err(e) => Err(e),
    }
}

/// Snapshot of the told property hierarchy captured from the completed core run so
/// [`Saturation::visit_property_hierarchy`] stays exact when only [`SplitAnswer`] is retained,
/// preserving roles that occurred only in removed, projected, or detached axioms.
#[derive(Clone, Debug, Default)]
pub(crate) struct RoleHierarchySnapshot {
    object: Vec<(String, bool, Vec<usize>)>,
    data: Vec<(String, bool, Vec<usize>)>,
}

impl RoleHierarchySnapshot {
    fn capture_kind(
        sat: &Saturation,
        object: bool,
        extra_iris: &[&str],
        meter: &Meter<'_>,
        limits: &Limits,
    ) -> Result<Vec<(String, bool, Vec<usize>)>, Error> {
        let scope = MeterScope::new(meter);
        let mut raw: Vec<(String, bool, Vec<String>)> = Vec::new();
        let mut err: Option<Error> = None;
        let mut ops = 0usize;
        let _ = sat.visit_property_hierarchy(object, &mut |p, empty, sups| {
            ops += 1;
            if ops.is_multiple_of(POLL_STEP)
                && let Err(e) = poll(limits)
            {
                err = Some(e);
                return false;
            }
            let mut list: Vec<String> = Vec::new();
            for s in sups {
                ops += 1;
                if ops.is_multiple_of(POLL_STEP)
                    && let Err(e) = poll(limits)
                {
                    err = Some(e);
                    return false;
                }
                if !meter.grow(s.len()) || !meter.push(&mut list, s.to_owned()) {
                    err = Some(mem_err(limits));
                    return false;
                }
            }
            list.sort_unstable();
            list.dedup();
            if !meter.grow(p.len()) || !meter.push(&mut raw, (p.to_owned(), empty, list)) {
                err = Some(mem_err(limits));
                return false;
            }
            true
        });
        if let Some(e) = err {
            return Err(e);
        }
        sort(&mut raw, limits)?;
        raw.dedup_by(|a, b| a.0 == b.0);

        // Preserve any property from the original ontology's non-declaration signature that
        // appeared only in removed/projected/detached axioms, inheriting owl:top*Property
        // superproperties when that built-in property exists in the core role table.
        let top_iri = if object {
            vocab::OWL_TOP_OBJECT_PROPERTY
        } else {
            vocab::OWL_TOP_DATA_PROPERTY
        };
        let bottom_iri = if object {
            vocab::OWL_BOTTOM_OBJECT_PROPERTY
        } else {
            vocab::OWL_BOTTOM_DATA_PROPERTY
        };
        if !extra_iris.is_empty() {
            let mut top_guard: Option<MeterGuard<'_, '_>> = None;
            let top_entry: Option<(bool, Vec<String>)> =
                match raw.binary_search_by(|(name, _, _)| name.as_str().cmp(top_iri)) {
                    Ok(ti) => {
                        let existing = &raw[ti].2;
                        let cap = existing.len().saturating_add(1);
                        let str_bytes = existing
                            .iter()
                            .fold(top_iri.len(), |acc, s| acc.saturating_add(s.len()));
                        let clone_bytes = cap
                            .saturating_mul(std::mem::size_of::<String>())
                            .saturating_add(str_bytes);
                        let guard =
                            MeterGuard::admit(meter, clone_bytes).ok_or_else(|| mem_err(limits))?;
                        top_guard = Some(guard);
                        let mut sups = Vec::with_capacity(cap);
                        for (si, s) in existing.iter().enumerate() {
                            if si.is_multiple_of(POLL_STEP) {
                                poll(limits)?;
                            }
                            sups.push(s.clone());
                        }
                        sups.push(top_iri.to_owned());
                        sups.sort_unstable();
                        sups.dedup();
                        Some((raw[ti].1, sups))
                    }
                    Err(_) => None,
                };
            // Appends can break the sorted order of raw. Search only
            // the captured prefix until the final sort and deduplication.
            let captured = raw.len();
            let mut added = false;
            for (i, &iri) in extra_iris.iter().enumerate() {
                if i.is_multiple_of(POLL_STEP) {
                    poll(limits)?;
                }
                if raw[..captured]
                    .binary_search_by(|(name, _, _)| name.as_str().cmp(iri))
                    .is_ok()
                {
                    continue;
                }
                let is_bottom = iri == bottom_iri;
                let (empty, sups) = match &top_entry {
                    Some((e, list)) => {
                        let mut cloned: Vec<String> = Vec::new();
                        for s in list {
                            admit(meter.grow(s.len()), limits)?;
                            admit(meter.push(&mut cloned, s.clone()), limits)?;
                        }
                        (*e || is_bottom, cloned)
                    }
                    None => (is_bottom, Vec::new()),
                };
                admit(meter.grow(iri.len()), limits)?;
                admit(meter.push(&mut raw, (iri.to_owned(), empty, sups)), limits)?;
                added = true;
            }
            drop(top_entry);
            drop(top_guard);
            if added {
                sort(&mut raw, limits)?;
                raw.dedup_by(|a, b| a.0 == b.0);
            }
        }

        let (mut idx, _idx_bytes): (FxHashMap<&str, usize>, usize) =
            hash_map_with_cap_admitted(meter, raw.len(), limits)?;
        for (i, (name, _, _)) in raw.iter().enumerate() {
            if i.is_multiple_of(POLL_STEP) {
                poll(limits)?;
            }
            idx.insert(name.as_str(), i);
        }
        let mut out: Vec<(String, bool, Vec<usize>)> =
            vec_with_cap_admitted(meter, raw.len(), limits)?;
        let mut kept_bytes = vec_bytes(&out);
        for (i, (name, empty, sups)) in raw.iter().enumerate() {
            if i.is_multiple_of(POLL_STEP) {
                poll(limits)?;
            }
            let mut sup_ids: Vec<usize> = Vec::new();
            for s in sups {
                if let Some(&sid) = idx.get(s.as_str()) {
                    admit(meter.push(&mut sup_ids, sid), limits)?;
                }
            }
            sup_ids.sort_unstable();
            sup_ids.dedup();
            admit(meter.grow(name.len()), limits)?;
            let owned_name = name.clone();
            kept_bytes = kept_bytes
                .saturating_add(owned_name.capacity())
                .saturating_add(vec_bytes(&sup_ids));
            out.push((owned_name, *empty, sup_ids));
        }
        drop(idx);
        drop(raw);
        scope.settle(0, kept_bytes);
        Ok(out)
    }

    pub(super) fn capture(
        sat: &Saturation,
        extra_object: &[ObjectProperty],
        extra_data: &[DataProperty],
        meter: &Meter<'_>,
        limits: &Limits,
    ) -> Result<Self, Error> {
        let obj_iris: Vec<&str> = {
            let mut v = vec_with_cap_admitted(meter, extra_object.len(), limits)?;
            for (i, p) in extra_object.iter().enumerate() {
                if i.is_multiple_of(POLL_STEP) {
                    poll(limits)?;
                }
                v.push(p.as_str());
            }
            v
        };
        let obj_iris_bytes = vec_bytes(&obj_iris);
        let data_iris: Vec<&str> = {
            let mut v = vec_with_cap_admitted(meter, extra_data.len(), limits)?;
            for p in extra_data {
                v.push(p.as_str());
            }
            v
        };
        let data_iris_bytes = vec_bytes(&data_iris);
        let obj_res = Self::capture_kind(sat, true, &obj_iris, meter, limits);
        drop(obj_iris);
        meter.free(obj_iris_bytes);
        let object = match obj_res {
            Ok(v) => v,
            Err(e) => {
                drop(data_iris);
                meter.free(data_iris_bytes);
                return Err(e);
            }
        };
        let data_res = Self::capture_kind(sat, false, &data_iris, meter, limits);
        drop(data_iris);
        meter.free(data_iris_bytes);
        let data = match data_res {
            Ok(v) => v,
            Err(e) => {
                let obj_owned = Self {
                    object,
                    data: Vec::new(),
                }
                .owned_bytes();
                meter.free(obj_owned);
                return Err(e);
            }
        };
        Ok(Self { object, data })
    }

    pub(super) fn owned_bytes(&self) -> usize {
        self.owned_bytes_poll(&mut |_| Ok::<(), std::convert::Infallible>(()))
            .unwrap_or_else(|e| match e {})
    }

    pub(super) fn owned_bytes_poll<E>(
        &self,
        tick: &mut impl FnMut(usize) -> Result<(), E>,
    ) -> Result<usize, E> {
        let mut measure = |rows: &Vec<(String, bool, Vec<usize>)>| -> Result<usize, E> {
            let mut bytes =
                rows.capacity()
                    .saturating_mul(std::mem::size_of::<(String, bool, Vec<usize>)>());
            for (name, _, sups) in rows {
                tick(1)?;
                bytes = bytes
                    .saturating_add(name.capacity())
                    .saturating_add(sups.capacity().saturating_mul(std::mem::size_of::<usize>()));
            }
            Ok(bytes)
        };
        Ok(measure(&self.object)?.saturating_add(measure(&self.data)?))
    }

    pub(super) fn visit(
        &self,
        object: bool,
        visit: &mut dyn FnMut(&str, bool, &mut dyn Iterator<Item = &str>) -> bool,
    ) -> bool {
        let rows = if object { &self.object } else { &self.data };
        for (name, empty, sups) in rows {
            let mut iter = sups.iter().map(|&i| rows[i].0.as_str());
            if !visit(name.as_str(), *empty, &mut iter) {
                return false;
            }
        }
        true
    }
}

pub(super) fn enabled(_limits: &Limits) -> bool {
    #[cfg(test)]
    if _limits.no_projection {
        return false;
    }
    true
}

fn forced(_limits: &Limits) -> bool {
    #[cfg(test)]
    {
        _limits.force_projection
    }
    #[cfg(not(test))]
    {
        false
    }
}

pub(super) fn should_attempt(candidates: usize, limits: &Limits) -> bool {
    if forced(limits) {
        candidates > 0
    } else {
        candidates >= MIN_PROJECTED_DEFS.min(MIN_DETACHED_ASSERTIONS)
    }
}

/// Constant-time screen shared with `interchangeable_scan`.
pub(super) fn trigger(ax: &K) -> bool {
    match ax {
        K::EquivalentClasses(cs) if cs.len() == 2 => {
            matches!(
                (cs.first(), cs.last()),
                (Some(C::Class(_)), Some(other)) | (Some(other), Some(C::Class(_)))
                    if !matches!(other, C::Class(_))
            )
        }
        K::ClassAssertion(C::ObjectSomeValuesFrom(OPE::Property(_), _), Individual::Named(_)) => {
            true
        }
        _ => false,
    }
}

fn is_ordinary_class(c: &Class) -> bool {
    !matches!(c.as_str(), vocab::OWL_THING | vocab::OWL_NOTHING)
}

fn is_builtin_object_property(p: &ObjectProperty) -> bool {
    matches!(
        p.as_str(),
        vocab::OWL_TOP_OBJECT_PROPERTY | vocab::OWL_BOTTOM_OBJECT_PROPERTY
    )
}

/// Checks whether `expr` is a positive definition body (built from classes,
/// intersections, unions, and existential restrictions over non-builtin object properties).
fn is_positive_def_body(expr: &C, left: &mut usize) -> bool {
    if *left == 0 {
        return false;
    }
    *left -= 1;
    match expr {
        C::Class(_) => true,
        C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => {
            !cs.is_empty() && cs.iter().all(|c| is_positive_def_body(c, left))
        }
        C::ObjectSomeValuesFrom(prop, filler) => {
            !is_builtin_object_property(prop.named()) && is_positive_def_body(filler, left)
        }
        _ => false,
    }
}

/// If `ax` is a candidate named positive definition `A ≡ body`, returns `(A, body)`.
fn candidate_definition(ax: &K) -> Option<(&Class, &C)> {
    let K::EquivalentClasses(cs) = ax else {
        return None;
    };
    if cs.len() != 2 {
        return None;
    }
    let mut iter = cs.iter();
    let (a, b) = (iter.next()?, iter.next()?);
    let (c, body) = match (a, b) {
        (C::Class(c), body) if is_ordinary_class(c) && !matches!(body, C::Class(_)) => (c, body),
        (body, C::Class(c)) if is_ordinary_class(c) && !matches!(body, C::Class(_)) => (c, body),
        _ => return None,
    };
    let mut left = MAX_EXPR_NODES;
    is_positive_def_body(body, &mut left).then_some((c, body))
}

fn collect_expr_classes<'a>(
    expr: &'a C,
    out: &mut Vec<&'a Class>,
    meter: &Meter<'_>,
    limits: &Limits,
) -> Result<(), Error> {
    match expr {
        C::Class(c) => {
            if is_ordinary_class(c) {
                admit(meter.push(out, c), limits)?;
            }
        }
        C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => {
            for c in cs {
                collect_expr_classes(c, out, meter, limits)?;
            }
        }
        C::ObjectSomeValuesFrom(_, f) => collect_expr_classes(f, out, meter, limits)?,
        _ => {}
    }
    Ok(())
}

/// Checked certificate for detached existential ABox assertions `(∃p.F)(a)`.
struct DetachedAssertions {
    /// Sorted, deduplicated original named individuals (met in detached assertions).
    subjects: Vec<NamedIndividual>,
    /// Distinct filler classes (when assertions use named class fillers) kept for
    /// certificate inspection/diagnostics.
    #[allow(dead_code)]
    fillers: Vec<Class>,
    /// Number of detached assertion axioms.
    assertion_count: usize,
}

/// Evaluates an object property expression on the 2-element full model `I_2`:
/// - `owl:topObjectProperty` is forbidden (`None`) because disjoint unions do not preserve it.
/// - `owl:bottomObjectProperty` is `∅` (`Some(false)`).
/// - Every ordinary named object property (and its inverse) is `Δ × Δ` (`Some(true)`).
fn two_element_role_full(prop: &OPE) -> Option<bool> {
    match prop.named().as_str() {
        vocab::OWL_TOP_OBJECT_PROPERTY => None,
        vocab::OWL_BOTTOM_OBJECT_PROPERTY => Some(false),
        _ => Some(true),
    }
}

/// Evaluates a class expression on the 2-element full model `I_2` where `|Δ| = 2`,
/// every ordinary class equals `Δ`, `owl:Thing = Δ`, `owl:Nothing = ∅`, and every
/// ordinary object property equals `Δ × Δ`.
///
/// Crucially, every operand of `ObjectIntersectionOf` and `ObjectUnionOf` is validated
/// unconditionally (never short-circuiting on a false conjunct or true disjunct) so that
/// unsupported constructors (`ObjectOneOf`, `ObjectHasValue`, data restrictions) and
/// forbidden built-in roles (`owl:topObjectProperty`) anywhere in the expression tree
/// always reject the detached certificate.
fn eval_two_element_expr(
    expr: &C,
    left: &mut usize,
    ops: &mut usize,
    limits: &Limits,
) -> Result<Option<bool>, Error> {
    *ops += 1;
    if (*ops).is_multiple_of(POLL_STEP) {
        poll(limits)?;
    }
    if *left == 0 {
        return Ok(None);
    }
    *left -= 1;
    match expr {
        C::Class(c) => Ok(Some(match c.as_str() {
            vocab::OWL_THING => true,
            vocab::OWL_NOTHING => false,
            _ => true,
        })),
        C::ObjectIntersectionOf(cs) => {
            let mut all = true;
            for c in cs {
                let Some(v) = eval_two_element_expr(c, left, ops, limits)? else {
                    return Ok(None);
                };
                all &= v;
            }
            Ok(Some(all))
        }
        C::ObjectUnionOf(cs) => {
            let mut any = false;
            for c in cs {
                let Some(v) = eval_two_element_expr(c, left, ops, limits)? else {
                    return Ok(None);
                };
                any |= v;
            }
            Ok(Some(any))
        }
        C::ObjectComplementOf(c) => Ok(eval_two_element_expr(c, left, ops, limits)?.map(|v| !v)),
        C::ObjectSomeValuesFrom(prop, filler) => {
            let Some(full) = two_element_role_full(prop) else {
                return Ok(None);
            };
            let Some(f) = eval_two_element_expr(filler, left, ops, limits)? else {
                return Ok(None);
            };
            Ok(Some(full && f))
        }
        C::ObjectAllValuesFrom(prop, filler) => {
            let Some(full) = two_element_role_full(prop) else {
                return Ok(None);
            };
            let Some(f) = eval_two_element_expr(filler, left, ops, limits)? else {
                return Ok(None);
            };
            Ok(Some(!full || f))
        }
        C::ObjectHasSelf(prop) => Ok(two_element_role_full(prop)),
        C::ObjectMinCardinality(n, prop, filler) => {
            let Some(full) = two_element_role_full(prop) else {
                return Ok(None);
            };
            let f = match filler {
                Some(c) => match eval_two_element_expr(c, left, ops, limits)? {
                    Some(v) => v,
                    None => return Ok(None),
                },
                None => true,
            };
            let count = if full && f { 2u32 } else { 0u32 };
            Ok(Some(count >= *n))
        }
        C::ObjectMaxCardinality(n, prop, filler) => {
            let Some(full) = two_element_role_full(prop) else {
                return Ok(None);
            };
            let f = match filler {
                Some(c) => match eval_two_element_expr(c, left, ops, limits)? {
                    Some(v) => v,
                    None => return Ok(None),
                },
                None => true,
            };
            let count = if full && f { 2u32 } else { 0u32 };
            Ok(Some(count <= *n))
        }
        C::ObjectExactCardinality(n, prop, filler) => {
            let Some(full) = two_element_role_full(prop) else {
                return Ok(None);
            };
            let f = match filler {
                Some(c) => match eval_two_element_expr(c, left, ops, limits)? {
                    Some(v) => v,
                    None => return Ok(None),
                },
                None => true,
            };
            let count = if full && f { 2u32 } else { 0u32 };
            Ok(Some(count == *n))
        }
        C::ObjectOneOf(_)
        | C::ObjectHasValue(..)
        | C::DataSomeValuesFrom(..)
        | C::DataAllValuesFrom(..)
        | C::DataHasValue(..)
        | C::DataMinCardinality(..)
        | C::DataMaxCardinality(..)
        | C::DataExactCardinality(..) => Ok(None),
    }
}

/// Checks whether a single axiom holds in the 2-element full model `I_2`, validating every
/// nested constructor and property occurrence without short-circuiting to `true`.
fn check_axiom_two_element(ax: &K, ops: &mut usize, limits: &Limits) -> Result<bool, Error> {
    let mut left = MAX_EXPR_NODES * 4;
    match ax {
        K::Declaration(_)
        | K::AnnotationAssertion(..)
        | K::SubAnnotationPropertyOf(..)
        | K::AnnotationPropertyDomain(..)
        | K::AnnotationPropertyRange(..) => Ok(true),
        K::SubClassOf(a, b) => {
            let Some(va) = eval_two_element_expr(a, &mut left, ops, limits)? else {
                return Ok(false);
            };
            let Some(vb) = eval_two_element_expr(b, &mut left, ops, limits)? else {
                return Ok(false);
            };
            Ok(!va || vb)
        }
        K::EquivalentClasses(cs) => {
            let mut first = None;
            for c in cs {
                let Some(v) = eval_two_element_expr(c, &mut left, ops, limits)? else {
                    return Ok(false);
                };
                match first {
                    None => first = Some(v),
                    Some(f) if f != v => return Ok(false),
                    _ => {}
                }
            }
            Ok(true)
        }
        K::DisjointClasses(cs) => {
            let mut trues = 0usize;
            for c in cs {
                let Some(v) = eval_two_element_expr(c, &mut left, ops, limits)? else {
                    return Ok(false);
                };
                if v {
                    trues += 1;
                    if trues > 1 {
                        return Ok(false);
                    }
                }
            }
            Ok(true)
        }
        K::DisjointUnion(c, cs) => {
            let Some(lhs) = eval_two_element_expr(&C::Class(c.clone()), &mut left, ops, limits)?
            else {
                return Ok(false);
            };
            let mut trues = 0usize;
            for x in cs {
                let Some(v) = eval_two_element_expr(x, &mut left, ops, limits)? else {
                    return Ok(false);
                };
                if v {
                    trues += 1;
                    if trues > 1 {
                        return Ok(false);
                    }
                }
            }
            Ok(lhs == (trues == 1))
        }
        K::ObjectPropertyDomain(prop, c) | K::ObjectPropertyRange(prop, c) => {
            let Some(full) = two_element_role_full(prop) else {
                return Ok(false);
            };
            let Some(vc) = eval_two_element_expr(c, &mut left, ops, limits)? else {
                return Ok(false);
            };
            Ok(!full || vc)
        }
        K::SubObjectPropertyOf(sub, sup) => {
            let Some(sup_full) = two_element_role_full(sup) else {
                return Ok(false);
            };
            let sub_full = match sub {
                SubObjectPropertyExpression::Expression(p) => match two_element_role_full(p) {
                    Some(v) => v,
                    None => return Ok(false),
                },
                SubObjectPropertyExpression::Chain(ps) => {
                    if ps.is_empty() {
                        return Ok(false);
                    }
                    let mut all = true;
                    for p in ps {
                        *ops += 1;
                        if (*ops).is_multiple_of(POLL_STEP) {
                            poll(limits)?;
                        }
                        let Some(v) = two_element_role_full(p) else {
                            return Ok(false);
                        };
                        all &= v;
                    }
                    all
                }
            };
            Ok(!sub_full || sup_full)
        }
        K::EquivalentObjectProperties(ps) => {
            let mut first = None;
            for p in ps {
                *ops += 1;
                if (*ops).is_multiple_of(POLL_STEP) {
                    poll(limits)?;
                }
                let Some(v) = two_element_role_full(p) else {
                    return Ok(false);
                };
                match first {
                    None => first = Some(v),
                    Some(f) if f != v => return Ok(false),
                    _ => {}
                }
            }
            Ok(true)
        }
        K::InverseObjectProperties(a, b) => {
            Ok(match (two_element_role_full(a), two_element_role_full(b)) {
                (Some(va), Some(vb)) => va == vb,
                _ => false,
            })
        }
        K::TransitiveObjectProperty(p) | K::SymmetricObjectProperty(p) => {
            Ok(two_element_role_full(p).is_some())
        }
        K::ReflexiveObjectProperty(p) => Ok(two_element_role_full(p) == Some(true)),
        K::IrreflexiveObjectProperty(p)
        | K::AsymmetricObjectProperty(p)
        | K::FunctionalObjectProperty(p)
        | K::InverseFunctionalObjectProperty(p) => Ok(two_element_role_full(p) == Some(false)),
        K::DisjointObjectProperties(ps) => {
            let mut trues = 0usize;
            for p in ps {
                *ops += 1;
                if (*ops).is_multiple_of(POLL_STEP) {
                    poll(limits)?;
                }
                let Some(v) = two_element_role_full(p) else {
                    return Ok(false);
                };
                if v {
                    trues += 1;
                    if trues > 1 {
                        return Ok(false);
                    }
                }
            }
            Ok(true)
        }
        K::ClassAssertion(c, Individual::Named(n)) if !index::is_anonymous(n) => {
            Ok(eval_two_element_expr(c, &mut left, ops, limits)? == Some(true))
        }
        _ => Ok(false),
    }
}

/// Checks whether a class expression mentions any object property in `detached_roles`.
fn expr_mentions_any_role(
    expr: &C,
    detached_roles: &FxHashSet<&str>,
    ops: &mut usize,
    limits: &Limits,
) -> Result<bool, Error> {
    *ops += 1;
    if (*ops).is_multiple_of(POLL_STEP) {
        poll(limits)?;
    }
    match expr {
        C::Class(_)
        | C::ObjectOneOf(_)
        | C::DataSomeValuesFrom(..)
        | C::DataAllValuesFrom(..)
        | C::DataHasValue(..)
        | C::DataMinCardinality(..)
        | C::DataMaxCardinality(..)
        | C::DataExactCardinality(..) => Ok(false),
        C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => {
            for c in cs {
                if expr_mentions_any_role(c, detached_roles, ops, limits)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        C::ObjectComplementOf(c) => expr_mentions_any_role(c, detached_roles, ops, limits),
        C::ObjectSomeValuesFrom(p, c) | C::ObjectAllValuesFrom(p, c) => {
            if detached_roles.contains(p.named().as_str()) {
                return Ok(true);
            }
            expr_mentions_any_role(c, detached_roles, ops, limits)
        }
        C::ObjectHasValue(p, _) | C::ObjectHasSelf(p) => {
            Ok(detached_roles.contains(p.named().as_str()))
        }
        C::ObjectMinCardinality(_, p, c)
        | C::ObjectMaxCardinality(_, p, c)
        | C::ObjectExactCardinality(_, p, c) => {
            if detached_roles.contains(p.named().as_str()) {
                return Ok(true);
            }
            match c.as_deref() {
                Some(f) => expr_mentions_any_role(f, detached_roles, ops, limits),
                None => Ok(false),
            }
        }
    }
}

/// Attempts to build a checked [`DetachedAssertions`] certificate over `rows`.
/// Returns `Ok(None)` when no assertions exist or any soundness condition fails.
fn try_detach_assertions(
    rows: &[&K],
    ind_refs: &mut Vec<&NamedIndividual>,
    meter: &Meter<'_>,
    limits: &Limits,
) -> Result<Option<(DetachedAssertions, Vec<bool>)>, Error> {
    let scope = MeterScope::new(meter);
    let mut detached_roles: FxHashSet<&str> = FxHashSet::default();
    let mut detached_roles_bytes = 0usize;
    let mut assertion_count = 0usize;
    let mut filler_set: FxHashSet<&Class> = FxHashSet::default();
    let mut filler_set_bytes = 0usize;

    for (i, &ax) in rows.iter().enumerate() {
        if i.is_multiple_of(POLL_STEP) {
            poll(limits)?;
        }
        if !logical(ax) {
            continue;
        }
        match ax {
            K::ClassAssertion(
                C::ObjectSomeValuesFrom(OPE::Property(p), filler),
                Individual::Named(n),
            ) if !index::is_anonymous(n) && !is_builtin_object_property(p) => {
                hash_set_insert_admitted(
                    meter,
                    &mut detached_roles,
                    &mut detached_roles_bytes,
                    p.as_str(),
                    limits,
                )?;
                assertion_count += 1;
                if let C::Class(fc) = filler.as_ref()
                    && is_ordinary_class(fc)
                {
                    hash_set_insert_admitted(
                        meter,
                        &mut filler_set,
                        &mut filler_set_bytes,
                        fc,
                        limits,
                    )?;
                }
            }
            K::ClassAssertion(..)
            | K::ObjectPropertyAssertion(..)
            | K::NegativeObjectPropertyAssertion(..)
            | K::DataPropertyAssertion(..)
            | K::NegativeDataPropertyAssertion(..)
            | K::SameIndividual(..)
            | K::DifferentIndividuals(..)
            | K::HasKey(..)
            | K::DlSafeRule(..) => {
                return Ok(None);
            }
            _ => {}
        }
    }

    if assertion_count == 0 {
        return Ok(None);
    }

    // Verify role isolation and the 2-element full model over EVERY axiom in the ontology.
    let mut ops = 0usize;
    for (i, &ax) in rows.iter().enumerate() {
        if i.is_multiple_of(POLL_STEP) {
            poll(limits)?;
        }
        if !logical(ax) {
            continue;
        }
        if !check_axiom_two_element(ax, &mut ops, limits)? {
            return Ok(None);
        }
        // Check role isolation for every detached property `p`.
        match ax {
            K::Declaration(_) => {}
            K::ClassAssertion(
                C::ObjectSomeValuesFrom(OPE::Property(_), filler),
                Individual::Named(_),
            ) => {
                if expr_mentions_any_role(filler, &detached_roles, &mut ops, limits)? {
                    return Ok(None);
                }
            }
            K::SubClassOf(a, b) => {
                if expr_mentions_any_role(a, &detached_roles, &mut ops, limits)?
                    || expr_mentions_any_role(b, &detached_roles, &mut ops, limits)?
                {
                    return Ok(None);
                }
            }
            K::EquivalentClasses(cs) => {
                for c in cs {
                    if expr_mentions_any_role(c, &detached_roles, &mut ops, limits)? {
                        return Ok(None);
                    }
                }
            }
            K::DisjointClasses(cs) => {
                for c in cs {
                    if expr_mentions_any_role(c, &detached_roles, &mut ops, limits)? {
                        return Ok(None);
                    }
                }
            }
            K::DisjointUnion(_, cs) => {
                for c in cs {
                    if expr_mentions_any_role(c, &detached_roles, &mut ops, limits)? {
                        return Ok(None);
                    }
                }
            }
            K::ObjectPropertyDomain(p, c) | K::ObjectPropertyRange(p, c) => {
                if detached_roles.contains(p.named().as_str())
                    || expr_mentions_any_role(c, &detached_roles, &mut ops, limits)?
                {
                    return Ok(None);
                }
            }
            K::SubObjectPropertyOf(sub, sup) => {
                let sup_det = detached_roles.contains(sup.named().as_str());
                let mut sub_mentions_det = false;
                let mut has_det_inverse = false;
                match sub {
                    SubObjectPropertyExpression::Expression(p) => {
                        if detached_roles.contains(p.named().as_str()) {
                            sub_mentions_det = true;
                            if matches!(p, OPE::InverseOf(_)) {
                                has_det_inverse = true;
                            }
                        }
                    }
                    SubObjectPropertyExpression::Chain(ps) => {
                        for p in ps {
                            ops += 1;
                            if ops.is_multiple_of(POLL_STEP) {
                                poll(limits)?;
                            }
                            if detached_roles.contains(p.named().as_str()) {
                                sub_mentions_det = true;
                                if matches!(p, OPE::InverseOf(_)) {
                                    has_det_inverse = true;
                                }
                            }
                        }
                    }
                }
                if sup_det || sub_mentions_det {
                    // Only forward target `sup = Property(p)` with no inverse of any detached role
                    // in `sub` preserves `p^K = p^M ⊎ p^{I_2} ∪ (Δ^M × Δ^{I_2})`.
                    if !sup_det || !matches!(sup, OPE::Property(_)) || has_det_inverse {
                        return Ok(None);
                    }
                }
            }
            K::TransitiveObjectProperty(p) | K::ReflexiveObjectProperty(p) => {
                if detached_roles.contains(p.named().as_str()) && !matches!(p, OPE::Property(_)) {
                    return Ok(None);
                }
            }
            K::InverseObjectProperties(a, b) => {
                if detached_roles.contains(a.named().as_str())
                    || detached_roles.contains(b.named().as_str())
                {
                    return Ok(None);
                }
            }
            K::EquivalentObjectProperties(ps) => {
                for p in ps {
                    ops += 1;
                    if ops.is_multiple_of(POLL_STEP) {
                        poll(limits)?;
                    }
                    if detached_roles.contains(p.named().as_str()) {
                        return Ok(None);
                    }
                }
            }
            K::DisjointObjectProperties(ps) => {
                for p in ps {
                    ops += 1;
                    if ops.is_multiple_of(POLL_STEP) {
                        poll(limits)?;
                    }
                    if detached_roles.contains(p.named().as_str()) {
                        return Ok(None);
                    }
                }
            }
            K::SymmetricObjectProperty(p)
            | K::AsymmetricObjectProperty(p)
            | K::IrreflexiveObjectProperty(p)
            | K::FunctionalObjectProperty(p)
            | K::InverseFunctionalObjectProperty(p) => {
                if detached_roles.contains(p.named().as_str()) {
                    return Ok(None);
                }
            }
            _ => return Ok(None),
        }
    }

    let mut detached_mask = vec_filled_admitted(meter, rows.len(), false, limits)?;
    for (i, &ax) in rows.iter().enumerate() {
        if i.is_multiple_of(POLL_STEP) {
            poll(limits)?;
        }
        if matches!(
            ax,
            K::ClassAssertion(
                C::ObjectSomeValuesFrom(OPE::Property(_), _),
                Individual::Named(_)
            )
        ) {
            detached_mask[i] = true;
        }
    }

    let mut fillers: Vec<Class> = Vec::new();
    for (i, &fc) in filler_set.iter().enumerate() {
        if i.is_multiple_of(POLL_STEP) {
            poll(limits)?;
        }
        admit(meter.grow(fc.as_str().len()), limits)?;
        admit(meter.push(&mut fillers, fc.clone()), limits)?;
    }
    sort(&mut fillers, limits)?;

    drop_near_repeats(ind_refs, limits)?;
    sort(ind_refs, limits)?;
    ind_refs.dedup();
    let mut subjects: Vec<NamedIndividual> = Vec::new();
    for (i, &ind) in ind_refs.iter().enumerate() {
        if i.is_multiple_of(POLL_STEP) {
            poll(limits)?;
        }
        admit(meter.grow(ind.as_str().len()), limits)?;
        admit(meter.push(&mut subjects, ind.clone()), limits)?;
    }

    let kept_bytes = vec_bytes(&detached_mask)
        .saturating_add(vec_bytes(&subjects))
        .saturating_add(subjects.iter().map(|n| n.as_str().len()).sum::<usize>())
        .saturating_add(vec_bytes(&fillers))
        .saturating_add(fillers.iter().map(|c| c.as_str().len()).sum::<usize>());
    drop((detached_roles, filler_set));
    scope.settle(0, kept_bytes);

    Ok(Some((
        DetachedAssertions {
            subjects,
            fillers,
            assertion_count,
        },
        detached_mask,
    )))
}

/// Acyclic definition DAG entry for one projected named class.
struct ProjectedDef<'a> {
    /// Unified original class index in `all_classes`.
    class_idx: u32,
    /// Borrowed defining positive class expression.
    body: &'a C,
}

/// Full cold projection plan over borrowed input rows.
struct Plan<'a> {
    /// Borrow the input IRIs so the same ID map survives planning and all probes.
    class_id: FxHashMap<&'a str, u32>,
    class_id_bytes: usize,
    /// Sorted, deduplicated original ordinary classes (excluding `owl:Thing`/`owl:Nothing`).
    all_classes: Vec<Class>,
    /// Sorted, deduplicated original named individuals.
    all_individuals: Vec<NamedIndividual>,
    /// Sorted, deduplicated original object properties mentioned in non-declaration axioms.
    all_object_properties: Vec<ObjectProperty>,
    /// Sorted, deduplicated original data properties mentioned in non-declaration axioms.
    all_data_properties: Vec<DataProperty>,
    /// Optional checked detached ABox certificate.
    detached: Option<DetachedAssertions>,
    /// Projected definitions in deterministic bottom-up topological order.
    projected: Vec<ProjectedDef<'a>>,
    /// For each class index in `0..all_classes.len()`, `Some(pos)` in `projected` or `None` if core.
    proj_pos: Vec<Option<usize>>,
    /// Borrowed core axioms (excluding projected definitions, detached assertions,
    /// projected-class declarations, and detached-individual declarations).
    core_rows: Vec<&'a K>,
    /// Synthetic `Declaration(Class(c))` axioms preserving non-projected classes that would
    /// otherwise vanish from `core_rows` when projected definitions or detached assertions
    /// are removed.
    extra_core_decls: Vec<K>,
}

/// Runs iterative Tarjan SCC over candidate unique definitions `0..m` and marks every node
/// belonging to a cyclic SCC (size > 1 or self-loop) in `cyclic[u] = true`.
fn mark_cyclic_sccs(
    adj: &[Vec<usize>],
    active: &[bool],
    meter: &Meter<'_>,
    limits: &Limits,
) -> Result<Vec<bool>, Error> {
    let scope = MeterScope::new(meter);
    let m = adj.len();
    const UNVISITED: u32 = u32::MAX;
    let mut index = vec_filled_admitted(meter, m, UNVISITED, limits)?;
    let mut low = vec_filled_admitted(meter, m, 0u32, limits)?;
    let mut on_stack = vec_filled_admitted(meter, m, false, limits)?;
    let mut stack: Vec<usize> = Vec::new();
    let mut calls: Vec<(usize, usize)> = Vec::new();
    let mut cyclic = vec_filled_admitted(meter, m, false, limits)?;
    let mut comp: Vec<usize> = Vec::new();
    let mut next_idx = 0u32;
    let mut ops = 0usize;

    for start in 0..m {
        if !active[start] || index[start] != UNVISITED {
            continue;
        }
        calls.clear();
        admit(meter.push(&mut calls, (start, 0)), limits)?;
        index[start] = next_idx;
        low[start] = next_idx;
        next_idx += 1;
        admit(meter.push(&mut stack, start), limits)?;
        on_stack[start] = true;

        while let Some(&mut (u, ref mut edge_i)) = calls.last_mut() {
            ops += 1;
            if ops.is_multiple_of(POLL_STEP) {
                poll(limits)?;
            }
            if *edge_i < adj[u].len() {
                let v = adj[u][*edge_i];
                *edge_i += 1;
                if !active[v] {
                    continue;
                }
                if v == u {
                    cyclic[u] = true;
                }
                if index[v] == UNVISITED {
                    index[v] = next_idx;
                    low[v] = next_idx;
                    next_idx += 1;
                    admit(meter.push(&mut stack, v), limits)?;
                    on_stack[v] = true;
                    admit(meter.push(&mut calls, (v, 0)), limits)?;
                } else if on_stack[v] {
                    low[u] = low[u].min(index[v]);
                }
            } else {
                calls.pop();
                if let Some(&(parent, _)) = calls.last() {
                    low[parent] = low[parent].min(low[u]);
                }
                if low[u] == index[u] {
                    comp.clear();
                    while let Some(w) = stack.pop() {
                        on_stack[w] = false;
                        admit(meter.push(&mut comp, w), limits)?;
                        if w == u {
                            break;
                        }
                    }
                    if comp.len() > 1 {
                        for &w in &comp {
                            cyclic[w] = true;
                        }
                    }
                }
            }
        }
    }
    let kept = vec_bytes(&cyclic);
    drop((index, low, on_stack, stack, calls, comp));
    scope.settle(0, kept);
    Ok(cyclic)
}

fn any_disjunctive_polled(axioms: &[&K], limits: &Limits) -> Result<bool, Error> {
    let mut visited = 0usize;
    for &k in axioms {
        if !logical(k) || index::top_inclusion(k) {
            visited += 1;
            if visited.is_multiple_of(32) {
                poll(limits)?;
            }
            continue;
        }
        if profiles::el_first_polled(k, 32, &mut visited, &mut || poll(limits))?.is_some()
            && !dl::shape_polled_with_visits(k, 32, &mut visited, &mut || poll(limits))?.horn
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Bound both activation tests before building the signature. A strictly
/// increasing subsequence of declarations counts distinct classes even when
/// input rows repeat. Only a disjunction outside every candidate definition
/// is guaranteed to survive projection once detachment has been ruled out.
fn below_projection_threshold(rows: &[&K], limits: &Limits) -> Result<bool, Error> {
    let mut previous = None;
    let mut declared = 0;
    let mut definitions = 0usize;
    let mut blocked = false;
    let mut core_disjunction = false;
    let mut visits = 0;
    for (i, &ax) in rows.iter().enumerate() {
        if i.is_multiple_of(32) {
            poll(limits)?;
        }
        match ax {
            K::Declaration(Entity::Class(c)) if is_ordinary_class(c) => {
                if previous.is_none_or(|last| c > last) {
                    previous = Some(c);
                    declared += 1;
                }
            }
            K::EquivalentClasses(_) if candidate_definition(ax).is_some() => {
                definitions += 1;
            }
            K::ClassAssertion(
                C::ObjectSomeValuesFrom(OPE::Property(_), _),
                Individual::Named(_),
            ) => {}
            _ => {
                blocked |= matches!(
                    ax,
                    K::ClassAssertion(..)
                        | K::ObjectPropertyAssertion(..)
                        | K::NegativeObjectPropertyAssertion(..)
                        | K::DataPropertyAssertion(..)
                        | K::NegativeDataPropertyAssertion(..)
                        | K::SameIndividual(..)
                        | K::DifferentIndividuals(..)
                        | K::HasKey(..)
                        | K::DlSafeRule(..)
                ) && logical(ax);
                if !core_disjunction
                    && logical(ax)
                    && !index::top_inclusion(ax)
                    && profiles::el_first_polled(ax, 32, &mut visits, &mut || poll(limits))?
                        .is_some()
                    && !dl::shape_polled_with_visits(ax, 32, &mut visits, &mut || poll(limits))?
                        .horn
                {
                    core_disjunction = true;
                }
            }
        }
    }
    Ok(blocked
        && (definitions < MIN_PROJECTED_DEFS
            || (core_disjunction && definitions.saturating_mul(8) < declared)))
}

fn build_plan<'a>(
    rows: &[&'a K],
    meter: &Meter<'_>,
    limits: &Limits,
) -> Result<Option<Plan<'a>>, Error> {
    let scope = MeterScope::new(meter);
    let mut class_refs: Vec<&'a Class> = Vec::new();
    let mut ind_refs: Vec<&'a NamedIndividual> = Vec::new();
    let mut obj_prop_refs: Vec<&'a ObjectProperty> = Vec::new();
    let mut data_prop_refs: Vec<&'a DataProperty> = Vec::new();
    let mut has_anonymous = false;

    if !forced(limits) && rows.len() >= 16_384 && below_projection_threshold(rows, limits)? {
        return Ok(None);
    }
    let has_disjunctive = any_disjunctive_polled(rows, limits)?;
    let mut covered_candidates = 0;
    for (i, &ax) in rows.iter().enumerate() {
        if i.is_multiple_of(32) {
            poll(limits)?;
        }
        if has_disjunctive && bounds::enabled(limits) && bounds::covered_candidate(ax) {
            covered_candidates += 1;
        }
        if !logical(ax) {
            continue;
        }
        let is_decl = matches!(ax, K::Declaration(_));
        let mut reserved = false;
        visit_axiom_entities(ax, &mut |e| {
            if e.iri_str()
                .is_some_and(|s| s.starts_with(PROJ_PREFIX) || s.starts_with(dl_reduce::PREFIX))
            {
                reserved = true;
            }
            match e {
                EntityRef::Class(c) if is_ordinary_class(c) => {
                    admit(meter.push(&mut class_refs, c), limits)?;
                }
                EntityRef::NamedIndividual(n) => {
                    if index::is_anonymous(n) {
                        has_anonymous = true;
                    } else {
                        admit(meter.push(&mut ind_refs, n), limits)?;
                    }
                }
                EntityRef::ObjectProperty(p) if !is_decl => {
                    admit(meter.push(&mut obj_prop_refs, p), limits)?;
                }
                EntityRef::DataProperty(p) if !is_decl => {
                    admit(meter.push(&mut data_prop_refs, p), limits)?;
                }
                EntityRef::AnonymousIndividual => {
                    has_anonymous = true;
                }
                _ => {}
            }
            Ok::<(), Error>(())
        })?;
        if reserved {
            return Ok(None);
        }
    }

    drop_near_repeats(&mut class_refs, limits)?;
    sort(&mut class_refs, limits)?;
    class_refs.dedup();
    let n_classes = class_refs.len();
    if n_classes == 0 || n_classes > taxonomy::MAX_CLASS_COUNT {
        return Ok(None);
    }

    let mut all_classes: Vec<Class> = Vec::new();
    for (i, &c) in class_refs.iter().enumerate() {
        if i.is_multiple_of(POLL_STEP) {
            poll(limits)?;
        }
        admit(meter.grow(c.as_str().len()), limits)?;
        admit(meter.push(&mut all_classes, c.clone()), limits)?;
    }
    let (mut class_id, class_id_bytes): (FxHashMap<&'a str, u32>, usize) =
        hash_map_with_cap_admitted(meter, n_classes, limits)?;
    let refs_bytes = vec_bytes(&class_refs);
    for (i, c) in class_refs.into_iter().enumerate() {
        class_id.insert(c.as_str(), i as u32);
    }
    meter.free(refs_bytes);

    // Step 2: Check whether all ABox assertions can be detached with an explicit certificate.
    let (detached, detached_mask) = if has_anonymous {
        (None, None)
    } else {
        match try_detach_assertions(rows, &mut ind_refs, meter, limits)? {
            Some((det, mask)) => (Some(det), Some(mask)),
            None => (None, None),
        }
    };

    // Step 1: Identify unique positive definitions and anchors.
    let mut def_count: Vec<u8> = vec_filled_admitted(meter, n_classes, 0u8, limits)?;
    let mut def_entry: Vec<Option<(usize, &'a C)>> =
        vec_filled_admitted(meter, n_classes, None, limits)?;
    let mut is_cand_ax: Vec<bool> = vec_filled_admitted(meter, rows.len(), false, limits)?;

    for (i, &ax) in rows.iter().enumerate() {
        if i.is_multiple_of(POLL_STEP) {
            poll(limits)?;
        }
        if !logical(ax) || matches!(ax, K::Declaration(_)) {
            continue;
        }
        if detached_mask.as_deref().is_some_and(|m| m[i]) {
            continue;
        }
        if let Some((c, body)) = candidate_definition(ax)
            && let Some(&cid) = class_id.get(c.as_str())
        {
            let slot = &mut def_count[cid as usize];
            *slot = slot.saturating_add(1);
            if *slot == 1 {
                def_entry[cid as usize] = Some((i, body));
            } else {
                def_entry[cid as usize] = None;
            }
            is_cand_ax[i] = true;
        }
    }

    // Anchor every class mentioned by any retained logical axiom (including ambiguous definitions).
    let mut anchored = vec_filled_admitted(meter, n_classes, false, limits)?;
    for (i, &ax) in rows.iter().enumerate() {
        if i.is_multiple_of(POLL_STEP) {
            poll(limits)?;
        }
        if !logical(ax) || matches!(ax, K::Declaration(_)) {
            continue;
        }
        if detached_mask.as_deref().is_some_and(|m| m[i]) {
            continue;
        }
        if is_cand_ax[i]
            && let Some((c, _)) = candidate_definition(ax)
            && let Some(&cid) = class_id.get(c.as_str())
            && def_count[cid as usize] == 1
        {
            continue;
        }
        visit_axiom_entities(ax, &mut |e| {
            if let EntityRef::Class(c) = e
                && let Some(&cid) = class_id.get(c.as_str())
            {
                anchored[cid as usize] = true;
            }
            Ok::<(), Error>(())
        })?;
    }

    // Build dependency lists for all unique candidate definitions.
    let mut unique_classes: Vec<u32> = Vec::new();
    let mut class_to_unique: Vec<Option<usize>> =
        vec_filled_admitted(meter, n_classes, None, limits)?;
    for cid in 0..n_classes {
        if def_count[cid] == 1 {
            let pos = unique_classes.len();
            class_to_unique[cid] = Some(pos);
            admit(meter.push(&mut unique_classes, cid as u32), limits)?;
        }
    }
    let m = unique_classes.len();
    let mut deps_class: Vec<Vec<u32>> = vec_with_cap_admitted(meter, m, limits)?;
    let mut deps_unique: Vec<Vec<usize>> = vec_with_cap_admitted(meter, m, limits)?;
    let mut tmp_classes: Vec<&'a Class> = Vec::new();
    for (u, &cid) in unique_classes.iter().enumerate() {
        if u.is_multiple_of(POLL_STEP) {
            poll(limits)?;
        }
        let (_, body) = def_entry[cid as usize].expect("unique candidate");
        tmp_classes.clear();
        collect_expr_classes(body, &mut tmp_classes, meter, limits)?;
        let mut dc: Vec<u32> = Vec::new();
        let mut du: Vec<usize> = Vec::new();
        for c in &tmp_classes {
            if let Some(&dep_cid) = class_id.get(c.as_str()) {
                admit(meter.push(&mut dc, dep_cid), limits)?;
                if let Some(dep_u) = class_to_unique[dep_cid as usize] {
                    admit(meter.push(&mut du, dep_u), limits)?;
                }
            }
        }
        dc.sort_unstable();
        dc.dedup();
        du.sort_unstable();
        du.dedup();
        deps_class.push(dc);
        deps_unique.push(du);
    }

    // Close anchors over dependencies.
    let close_anchors = |anchored: &mut [bool]| -> Result<(), Error> {
        let mut q: Vec<u32> = Vec::new();
        let mut head = 0usize;
        for (cid, &is_a) in anchored.iter().enumerate() {
            if is_a && class_to_unique[cid].is_some() {
                admit(meter.push(&mut q, cid as u32), limits)?;
            }
        }
        let mut ops = 0usize;
        while head < q.len() {
            let cid = q[head];
            head += 1;
            ops += 1;
            if ops.is_multiple_of(POLL_STEP) {
                poll(limits)?;
            }
            if let Some(u) = class_to_unique[cid as usize] {
                for &dep_cid in &deps_class[u] {
                    if !anchored[dep_cid as usize] {
                        anchored[dep_cid as usize] = true;
                        if class_to_unique[dep_cid as usize].is_some() {
                            admit(meter.push(&mut q, dep_cid), limits)?;
                        }
                    }
                }
            }
        }
        let q_bytes = vec_bytes(&q);
        drop(q);
        meter.free(q_bytes);
        Ok(())
    };
    close_anchors(&mut anchored)?;

    // Run Tarjan SCC on remaining unanchored unique definitions; anchor cyclic SCCs and their deps.
    let mut active: Vec<bool> = vec_with_cap_admitted(meter, m, limits)?;
    for &cid in &unique_classes {
        active.push(!anchored[cid as usize]);
    }
    let cyclic = mark_cyclic_sccs(&deps_unique, &active, meter, limits)?;
    let mut any_cyclic = false;
    for (u, &is_cyc) in cyclic.iter().enumerate() {
        if is_cyc {
            anchored[unique_classes[u] as usize] = true;
            any_cyclic = true;
        }
    }
    if any_cyclic {
        close_anchors(&mut anchored)?;
    }

    // Collect remaining unanchored acyclic definitions and topologically sort bottom-up (Kahn).
    let mut is_proj_u: Vec<bool> = vec_with_cap_admitted(meter, m, limits)?;
    let mut proj_count = 0usize;
    for &cid in &unique_classes {
        let keep = !anchored[cid as usize];
        is_proj_u.push(keep);
        if keep {
            proj_count += 1;
        }
    }

    // Activation threshold check.
    let det_count = detached.as_ref().map_or(0, |d| d.assertion_count);
    if proj_count == 0 && det_count == 0 {
        return Ok(None);
    }
    if !forced(limits) {
        // Projecting the named intersections away also loses the
        // two named alternatives used to certify the union rows.
        if det_count == 0
            && covered_candidates >= MIN_PROJECTED_DEFS
            && covered_candidates >= proj_count
        {
            return Ok(None);
        }
        let big_disjunctive = has_disjunctive
            && (proj_count >= MIN_PROJECTED_DEFS || det_count >= MIN_DETACHED_ASSERTIONS);
        let huge_detached = det_count >= 1024;
        if !big_disjunctive && !huge_detached {
            return Ok(None);
        }
    }

    // Build reverse edges among projected definitions for deterministic bottom-up Kahn sort.
    let mut in_deg: Vec<u32> = vec_filled_admitted(meter, m, 0u32, limits)?;
    let mut rev_adj: Vec<Vec<usize>> = vec_filled_admitted(meter, m, Vec::new(), limits)?;
    for u in 0..m {
        if !is_proj_u[u] {
            continue;
        }
        for &v in &deps_unique[u] {
            if is_proj_u[v] {
                in_deg[u] += 1;
                admit(meter.push(&mut rev_adj[v], u), limits)?;
            }
        }
    }
    // Use a min-heap (Reverse) on `u` (which is sorted by `class_idx` / IRI) for determinism.
    let mut ready_buf: Vec<std::cmp::Reverse<usize>> = Vec::new();
    for u in 0..m {
        if is_proj_u[u] && in_deg[u] == 0 {
            admit(meter.push(&mut ready_buf, std::cmp::Reverse(u)), limits)?;
        }
    }
    let mut ready = std::collections::BinaryHeap::from(ready_buf);
    let mut projected: Vec<ProjectedDef<'a>> = vec_with_cap_admitted(meter, proj_count, limits)?;
    let mut proj_pos: Vec<Option<usize>> = vec_filled_admitted(meter, n_classes, None, limits)?;
    let mut proj_ax_mask: Vec<bool> = vec_filled_admitted(meter, rows.len(), false, limits)?;
    let mut ops = 0usize;
    while let Some(std::cmp::Reverse(u)) = ready.pop() {
        ops += 1;
        if ops.is_multiple_of(POLL_STEP) {
            poll(limits)?;
        }
        let cid = unique_classes[u];
        let (ax_idx, body) = def_entry[cid as usize].expect("projected def");
        let pos = projected.len();
        proj_pos[cid as usize] = Some(pos);
        proj_ax_mask[ax_idx] = true;
        projected.push(ProjectedDef {
            class_idx: cid,
            body,
        });
        for &parent in &rev_adj[u] {
            in_deg[parent] -= 1;
            if in_deg[parent] == 0 {
                if ready.len() == ready.capacity() {
                    let old_cap = ready.capacity();
                    let new_cap = old_cap.saturating_mul(2).max(4);
                    admit(
                        meter.grow(new_cap.saturating_mul(std::mem::size_of::<usize>())),
                        limits,
                    )?;
                    ready.reserve_exact(new_cap - ready.len());
                    meter.free(old_cap.saturating_mul(std::mem::size_of::<usize>()));
                }
                ready.push(std::cmp::Reverse(parent));
            }
        }
    }
    debug_assert_eq!(projected.len(), proj_count);

    // Assemble borrowed core rows (preserving core RBox and non-projected declarations) and
    // track which non-projected classes already appear in `core_rows`.
    let mut core_seen: Vec<bool> = vec_filled_admitted(meter, n_classes, false, limits)?;
    let mut core_rows: Vec<&'a K> = Vec::new();
    for (i, &ax) in rows.iter().enumerate() {
        if i.is_multiple_of(POLL_STEP) {
            poll(limits)?;
        }
        if !logical(ax) {
            continue;
        }
        if proj_ax_mask[i] {
            continue;
        }
        if detached_mask.as_deref().is_some_and(|m| m[i]) {
            continue;
        }
        match ax {
            K::Declaration(Entity::Class(c))
                if class_id
                    .get(c.as_str())
                    .is_some_and(|&cid| proj_pos[cid as usize].is_some()) =>
            {
                continue;
            }
            K::Declaration(Entity::NamedIndividual(_)) if detached.is_some() => {
                continue;
            }
            _ => {}
        }
        visit_axiom_entities(ax, &mut |e| {
            if let EntityRef::Class(c) = e
                && let Some(&cid) = class_id.get(c.as_str())
            {
                core_seen[cid as usize] = true;
            }
            Ok::<(), Error>(())
        })?;
        admit(meter.push(&mut core_rows, ax), limits)?;
    }

    // Each probe batch classifies the core again. When the core still
    // needs disjunctive reasoning and retains over seven eighths of the
    // classes, try the original bounds once instead. Keep the separate
    // benefit of detaching assertions and of removing all disjunctions.
    if !forced(limits)
        && detached.is_none()
        && proj_count.saturating_mul(8) < n_classes
        && any_disjunctive_polled(&core_rows, limits)?
    {
        return Ok(None);
    }

    // A declined projection needs only the class signature. Assertion
    // graphs can repeat the same role millions of times. Sort their names
    // only for an accepted plan, reusing the order of detached subjects.
    if detached.is_none() {
        drop_near_repeats(&mut ind_refs, limits)?;
        sort(&mut ind_refs, limits)?;
        ind_refs.dedup();
    }
    sort(&mut obj_prop_refs, limits)?;
    obj_prop_refs.dedup();
    sort(&mut data_prop_refs, limits)?;
    data_prop_refs.dedup();

    let mut all_individuals: Vec<NamedIndividual> = Vec::new();
    for (i, &n) in ind_refs.iter().enumerate() {
        if i.is_multiple_of(POLL_STEP) {
            poll(limits)?;
        }
        admit(meter.grow(n.as_str().len()), limits)?;
        admit(meter.push(&mut all_individuals, n.clone()), limits)?;
    }
    let mut all_object_properties: Vec<ObjectProperty> = Vec::new();
    for (i, &p) in obj_prop_refs.iter().enumerate() {
        if i.is_multiple_of(POLL_STEP) {
            poll(limits)?;
        }
        admit(meter.grow(p.as_str().len()), limits)?;
        admit(meter.push(&mut all_object_properties, p.clone()), limits)?;
    }
    let mut all_data_properties: Vec<DataProperty> = Vec::new();
    for (i, &p) in data_prop_refs.iter().enumerate() {
        if i.is_multiple_of(POLL_STEP) {
            poll(limits)?;
        }
        admit(meter.grow(p.as_str().len()), limits)?;
        admit(meter.push(&mut all_data_properties, p.clone()), limits)?;
    }

    // Emit synthetic `Declaration(Class(c))` axioms for any non-projected class that occurred
    // only in removed projected definitions or detached assertions so the core taxonomy keeps
    // its node and reflexive subsumer row.
    let mut extra_core_decls: Vec<K> = Vec::new();
    let mut extra_core_decls_heap = 0usize;
    for cid in 0..n_classes {
        if cid.is_multiple_of(POLL_STEP) {
            poll(limits)?;
        }
        if proj_pos[cid].is_none() && !core_seen[cid] {
            let c = &all_classes[cid];
            admit(meter.grow(c.as_str().len()), limits)?;
            admit(
                meter.push(
                    &mut extra_core_decls,
                    K::Declaration(Entity::Class(c.clone())),
                ),
                limits,
            )?;
            extra_core_decls_heap = extra_core_decls_heap.saturating_add(c.as_str().len());
        }
    }

    drop(detached_mask);
    let kept_bytes = vec_bytes(&all_classes)
        .saturating_add(class_id_bytes)
        .saturating_add(all_classes.iter().map(|c| c.as_str().len()).sum::<usize>())
        .saturating_add(vec_bytes(&all_individuals))
        .saturating_add(
            all_individuals
                .iter()
                .map(|n| n.as_str().len())
                .sum::<usize>(),
        )
        .saturating_add(vec_bytes(&all_object_properties))
        .saturating_add(
            all_object_properties
                .iter()
                .map(|p| p.as_str().len())
                .sum::<usize>(),
        )
        .saturating_add(vec_bytes(&all_data_properties))
        .saturating_add(
            all_data_properties
                .iter()
                .map(|p| p.as_str().len())
                .sum::<usize>(),
        )
        .saturating_add(vec_bytes(&projected))
        .saturating_add(vec_bytes(&proj_pos))
        .saturating_add(vec_bytes(&core_rows))
        .saturating_add(vec_bytes(&extra_core_decls))
        .saturating_add(extra_core_decls_heap)
        .saturating_add(detached.as_ref().map_or(0, |d| {
            vec_bytes(&d.subjects)
                .saturating_add(d.subjects.iter().map(|n| n.as_str().len()).sum::<usize>())
                .saturating_add(vec_bytes(&d.fillers))
                .saturating_add(d.fillers.iter().map(|c| c.as_str().len()).sum::<usize>())
        }));
    scope.settle(0, kept_bytes);

    Ok(Some(Plan {
        class_id,
        class_id_bytes,
        all_classes,
        all_individuals,
        all_object_properties,
        all_data_properties,
        detached,
        projected,
        proj_pos,
        core_rows,
        extra_core_decls,
    }))
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum TargetKey {
    Top,
    Bottom,
    CoreClass(u32),
    Exist(OPE, u32),
    Inter(Vec<u32>),
    Union(Vec<u32>),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum SourceKey {
    Top,
    Bottom,
    CoreClass(u32),
    Exist(OPE, u32),
    Inter(Vec<u32>),
    Union(Vec<u32>),
}

fn target_key_clone_bytes(key: &TargetKey) -> usize {
    match key {
        TargetKey::Top | TargetKey::Bottom | TargetKey::CoreClass(_) => 0,
        TargetKey::Exist(prop, _) => prop.named().as_str().len(),
        TargetKey::Inter(v) | TargetKey::Union(v) => {
            v.len().saturating_mul(std::mem::size_of::<u32>())
        }
    }
}

fn target_key_owned_bytes(key: &TargetKey) -> usize {
    match key {
        TargetKey::Top | TargetKey::Bottom | TargetKey::CoreClass(_) => 0,
        TargetKey::Exist(prop, _) => prop.named().as_str().len(),
        TargetKey::Inter(v) | TargetKey::Union(v) => vec_bytes(v),
    }
}

fn source_key_clone_bytes(key: &SourceKey) -> usize {
    match key {
        SourceKey::Top | SourceKey::Bottom | SourceKey::CoreClass(_) => 0,
        SourceKey::Exist(prop, _) => prop.named().as_str().len(),
        SourceKey::Inter(v) | SourceKey::Union(v) => {
            v.len().saturating_mul(std::mem::size_of::<u32>())
        }
    }
}

fn source_key_owned_bytes(key: &SourceKey) -> usize {
    match key {
        SourceKey::Top | SourceKey::Bottom | SourceKey::CoreClass(_) => 0,
        SourceKey::Exist(prop, _) => prop.named().as_str().len(),
        SourceKey::Inter(v) | SourceKey::Union(v) => vec_bytes(v),
    }
}

/// Deduplicated target expression DAG.
struct TargetDag {
    nodes: Vec<TargetKey>,
    intern: FxHashMap<TargetKey, u32>,
    intern_table_bytes: usize,
    intern_key_heap_bytes: usize,
    /// Whether an `Inter` node is referenced inside an `Exist` or `Union` node and thus
    /// requires its own target proxy `R_t`.
    needs_proxy: Vec<bool>,
    /// For each projected def index `0..projected.len()`, its root `TargetId`.
    proj_target: Vec<u32>,
}

impl TargetDag {
    fn new(meter: &Meter<'_>, limits: &Limits) -> Result<Self, Error> {
        let mut dag = Self {
            nodes: Vec::new(),
            intern: FxHashMap::default(),
            intern_table_bytes: 0,
            intern_key_heap_bytes: 0,
            needs_proxy: Vec::new(),
            proj_target: Vec::new(),
        };
        dag.intern_node(TargetKey::Top, 0, meter, limits)?;
        dag.intern_node(TargetKey::Bottom, 0, meter, limits)?;
        Ok(dag)
    }

    fn top_id() -> u32 {
        0
    }

    fn bottom_id() -> u32 {
        1
    }

    fn intern_node(
        &mut self,
        key: TargetKey,
        key_already_admitted: usize,
        meter: &Meter<'_>,
        limits: &Limits,
    ) -> Result<u32, Error> {
        if let Some(&id) = self.intern.get(&key) {
            drop(key);
            meter.free(key_already_admitted);
            return Ok(id);
        }
        let id = self.nodes.len() as u32;
        let auto_proxy = matches!(key, TargetKey::Exist(..) | TargetKey::Union(_));
        let clone_bytes = target_key_clone_bytes(&key);
        if !meter.grow(clone_bytes) {
            drop(key);
            meter.free(key_already_admitted);
            return Err(mem_err(limits));
        }
        let node_copy = key.clone();
        let actual_clone = target_key_owned_bytes(&node_copy);
        if actual_clone > clone_bytes && !meter.grow(actual_clone - clone_bytes) {
            drop(node_copy);
            drop(key);
            meter.free(clone_bytes.saturating_add(key_already_admitted));
            return Err(mem_err(limits));
        }
        if !meter.push(&mut self.nodes, node_copy) {
            drop(key);
            meter.free(
                actual_clone
                    .max(clone_bytes)
                    .saturating_add(key_already_admitted),
            );
            return Err(mem_err(limits));
        }
        if !meter.push(&mut self.needs_proxy, auto_proxy) {
            drop(key);
            meter.free(key_already_admitted);
            return Err(mem_err(limits));
        }
        if let Err(e) = hash_map_insert_admitted(
            meter,
            &mut self.intern,
            &mut self.intern_table_bytes,
            key,
            id,
            limits,
        ) {
            meter.free(key_already_admitted);
            return Err(e);
        }
        self.intern_key_heap_bytes = self
            .intern_key_heap_bytes
            .saturating_add(key_already_admitted);
        Ok(id)
    }

    /// Drops the deduplication hash map once lowering completes, releasing its table and
    /// cloned key heap bytes from `meter`.
    fn finish_intern(&mut self, meter: &Meter<'_>) {
        let freed = self
            .intern_table_bytes
            .saturating_add(self.intern_key_heap_bytes);
        self.intern = FxHashMap::default();
        self.intern_table_bytes = 0;
        self.intern_key_heap_bytes = 0;
        meter.free(freed);
    }

    fn owned_bytes(&self) -> usize {
        vec_bytes(&self.nodes)
            .saturating_add(self.nodes.iter().map(target_key_owned_bytes).sum::<usize>())
            .saturating_add(vec_bytes(&self.needs_proxy))
            .saturating_add(vec_bytes(&self.proj_target))
            .saturating_add(self.intern_table_bytes)
            .saturating_add(self.intern_key_heap_bytes)
    }

    fn mark_child_proxy(&mut self, id: u32) {
        if matches!(self.nodes[id as usize], TargetKey::Inter(_)) {
            self.needs_proxy[id as usize] = true;
        }
    }

    fn lower_expr(
        &mut self,
        expr: &C,
        class_id: &FxHashMap<&str, u32>,
        proj_pos: &[Option<usize>],
        ops: &mut usize,
        meter: &Meter<'_>,
        limits: &Limits,
    ) -> Result<u32, Error> {
        *ops += 1;
        if (*ops).is_multiple_of(POLL_STEP) {
            poll(limits)?;
        }
        match expr {
            C::Class(c) => match c.as_str() {
                vocab::OWL_THING => Ok(Self::top_id()),
                vocab::OWL_NOTHING => Ok(Self::bottom_id()),
                iri => {
                    let cid = class_id[iri];
                    if let Some(pos) = proj_pos[cid as usize] {
                        Ok(self.proj_target[pos])
                    } else {
                        self.intern_node(TargetKey::CoreClass(cid), 0, meter, limits)
                    }
                }
            },
            C::ObjectSomeValuesFrom(prop, filler) => {
                let child = self.lower_expr(filler, class_id, proj_pos, ops, meter, limits)?;
                if child == Self::bottom_id() {
                    return Ok(Self::bottom_id());
                }
                self.mark_child_proxy(child);
                let prop_bytes = prop.named().as_str().len();
                admit(meter.grow(prop_bytes), limits)?;
                self.intern_node(
                    TargetKey::Exist(prop.clone(), child),
                    prop_bytes,
                    meter,
                    limits,
                )
            }
            C::ObjectIntersectionOf(cs) => {
                let mut kids = TrackedU32Vec::new(meter);
                for c in cs {
                    let id = self.lower_expr(c, class_id, proj_pos, ops, meter, limits)?;
                    if id == Self::bottom_id() {
                        return Ok(Self::bottom_id());
                    }
                    if id == Self::top_id() {
                        continue;
                    }
                    if let TargetKey::Inter(sub) = &self.nodes[id as usize] {
                        kids.extend_from_slice(sub, limits)?;
                    } else {
                        kids.push(id, limits)?;
                    }
                }
                kids.sort_dedup();
                match kids.len() {
                    0 => Ok(Self::top_id()),
                    1 => Ok(kids.first()),
                    _ => {
                        let (v, bytes) = kids.into_inner();
                        self.intern_node(TargetKey::Inter(v), bytes, meter, limits)
                    }
                }
            }
            C::ObjectUnionOf(cs) => {
                let mut kids = TrackedU32Vec::new(meter);
                for c in cs {
                    let id = self.lower_expr(c, class_id, proj_pos, ops, meter, limits)?;
                    if id == Self::top_id() {
                        return Ok(Self::top_id());
                    }
                    if id == Self::bottom_id() {
                        continue;
                    }
                    if let TargetKey::Union(sub) = &self.nodes[id as usize] {
                        kids.extend_from_slice(sub, limits)?;
                    } else {
                        kids.push(id, limits)?;
                    }
                }
                kids.sort_dedup();
                match kids.len() {
                    0 => Ok(Self::bottom_id()),
                    1 => Ok(kids.first()),
                    _ => {
                        let (v, bytes) = kids.into_inner();
                        for &k in &v {
                            self.mark_child_proxy(k);
                        }
                        self.intern_node(TargetKey::Union(v), bytes, meter, limits)
                    }
                }
            }
            _ => unreachable!("positive def body already validated"),
        }
    }

    fn proxy_class(id: u32) -> Class {
        Class::new(format!("{PROJ_PREFIX}R:{id}"))
    }

    fn proxy_class_len(id: u32) -> usize {
        PROJ_PREFIX.len() + 2 + decimal_len(id)
    }

    fn proxy_ce(&self, id: u32, all_classes: &[Class]) -> C {
        match &self.nodes[id as usize] {
            TargetKey::Top => C::Class(Class::thing()),
            TargetKey::Bottom => C::Class(Class::nothing()),
            TargetKey::CoreClass(cid) => C::Class(all_classes[*cid as usize].clone()),
            _ => {
                debug_assert!(self.needs_proxy[id as usize]);
                C::Class(Self::proxy_class(id))
            }
        }
    }

    fn proxy_ce_heap_bytes(&self, id: u32, all_classes: &[Class]) -> usize {
        match &self.nodes[id as usize] {
            TargetKey::Top => vocab::OWL_THING.len(),
            TargetKey::Bottom => vocab::OWL_NOTHING.len(),
            TargetKey::CoreClass(cid) => all_classes[*cid as usize].as_str().len(),
            _ => Self::proxy_class_len(id),
        }
    }
}

/// Deduplicated source expression DAG.
struct SourceDag {
    nodes: Vec<SourceKey>,
    intern: FxHashMap<SourceKey, u32>,
    intern_table_bytes: usize,
    intern_key_heap_bytes: usize,
    /// Whether this node needs a source proxy `L_s` (true for `Exist`, `Inter`, and any
    /// `Union` referenced inside an `Exist` or `Inter`).
    needs_proxy: Vec<bool>,
    /// For each projected def index `0..projected.len()`, its root `SourceId`.
    proj_source: Vec<u32>,
}

impl SourceDag {
    fn new(meter: &Meter<'_>, limits: &Limits) -> Result<Self, Error> {
        let mut dag = Self {
            nodes: Vec::new(),
            intern: FxHashMap::default(),
            intern_table_bytes: 0,
            intern_key_heap_bytes: 0,
            needs_proxy: Vec::new(),
            proj_source: Vec::new(),
        };
        dag.intern_node(SourceKey::Top, 0, meter, limits)?;
        dag.intern_node(SourceKey::Bottom, 0, meter, limits)?;
        Ok(dag)
    }

    fn top_id() -> u32 {
        0
    }

    fn bottom_id() -> u32 {
        1
    }

    fn intern_node(
        &mut self,
        key: SourceKey,
        key_already_admitted: usize,
        meter: &Meter<'_>,
        limits: &Limits,
    ) -> Result<u32, Error> {
        if let Some(&id) = self.intern.get(&key) {
            drop(key);
            meter.free(key_already_admitted);
            return Ok(id);
        }
        let id = self.nodes.len() as u32;
        let auto_proxy = matches!(key, SourceKey::Exist(..) | SourceKey::Inter(_));
        let clone_bytes = source_key_clone_bytes(&key);
        if !meter.grow(clone_bytes) {
            drop(key);
            meter.free(key_already_admitted);
            return Err(mem_err(limits));
        }
        let node_copy = key.clone();
        let actual_clone = source_key_owned_bytes(&node_copy);
        if actual_clone > clone_bytes && !meter.grow(actual_clone - clone_bytes) {
            drop(node_copy);
            drop(key);
            meter.free(clone_bytes.saturating_add(key_already_admitted));
            return Err(mem_err(limits));
        }
        if !meter.push(&mut self.nodes, node_copy) {
            drop(key);
            meter.free(
                actual_clone
                    .max(clone_bytes)
                    .saturating_add(key_already_admitted),
            );
            return Err(mem_err(limits));
        }
        if !meter.push(&mut self.needs_proxy, auto_proxy) {
            drop(key);
            meter.free(key_already_admitted);
            return Err(mem_err(limits));
        }
        if let Err(e) = hash_map_insert_admitted(
            meter,
            &mut self.intern,
            &mut self.intern_table_bytes,
            key,
            id,
            limits,
        ) {
            meter.free(key_already_admitted);
            return Err(e);
        }
        self.intern_key_heap_bytes = self
            .intern_key_heap_bytes
            .saturating_add(key_already_admitted);
        Ok(id)
    }

    /// Drops the deduplication hash map once lowering completes, releasing its table and
    /// cloned key heap bytes from `meter`.
    fn finish_intern(&mut self, meter: &Meter<'_>) {
        let freed = self
            .intern_table_bytes
            .saturating_add(self.intern_key_heap_bytes);
        self.intern = FxHashMap::default();
        self.intern_table_bytes = 0;
        self.intern_key_heap_bytes = 0;
        meter.free(freed);
    }

    fn owned_bytes(&self) -> usize {
        vec_bytes(&self.nodes)
            .saturating_add(self.nodes.iter().map(source_key_owned_bytes).sum::<usize>())
            .saturating_add(vec_bytes(&self.needs_proxy))
            .saturating_add(vec_bytes(&self.proj_source))
            .saturating_add(self.intern_table_bytes)
            .saturating_add(self.intern_key_heap_bytes)
    }

    fn mark_child_proxy(&mut self, id: u32) {
        if matches!(self.nodes[id as usize], SourceKey::Union(_)) {
            self.needs_proxy[id as usize] = true;
        }
    }

    fn lower_expr(
        &mut self,
        expr: &C,
        class_id: &FxHashMap<&str, u32>,
        proj_pos: &[Option<usize>],
        ops: &mut usize,
        meter: &Meter<'_>,
        limits: &Limits,
    ) -> Result<u32, Error> {
        *ops += 1;
        if (*ops).is_multiple_of(POLL_STEP) {
            poll(limits)?;
        }
        match expr {
            C::Class(c) => match c.as_str() {
                vocab::OWL_THING => Ok(Self::top_id()),
                vocab::OWL_NOTHING => Ok(Self::bottom_id()),
                iri => {
                    let cid = class_id[iri];
                    if let Some(pos) = proj_pos[cid as usize] {
                        Ok(self.proj_source[pos])
                    } else {
                        self.intern_node(SourceKey::CoreClass(cid), 0, meter, limits)
                    }
                }
            },
            C::ObjectSomeValuesFrom(prop, filler) => {
                let child = self.lower_expr(filler, class_id, proj_pos, ops, meter, limits)?;
                if child == Self::bottom_id() {
                    return Ok(Self::bottom_id());
                }
                self.mark_child_proxy(child);
                let prop_bytes = prop.named().as_str().len();
                admit(meter.grow(prop_bytes), limits)?;
                self.intern_node(
                    SourceKey::Exist(prop.clone(), child),
                    prop_bytes,
                    meter,
                    limits,
                )
            }
            C::ObjectIntersectionOf(cs) => {
                let mut kids = TrackedU32Vec::new(meter);
                for c in cs {
                    let id = self.lower_expr(c, class_id, proj_pos, ops, meter, limits)?;
                    if id == Self::bottom_id() {
                        return Ok(Self::bottom_id());
                    }
                    if id == Self::top_id() {
                        continue;
                    }
                    if let SourceKey::Inter(sub) = &self.nodes[id as usize] {
                        kids.extend_from_slice(sub, limits)?;
                    } else {
                        kids.push(id, limits)?;
                    }
                }
                kids.sort_dedup();
                match kids.len() {
                    0 => Ok(Self::top_id()),
                    1 => Ok(kids.first()),
                    _ => {
                        let (v, bytes) = kids.into_inner();
                        for &k in &v {
                            self.mark_child_proxy(k);
                        }
                        self.intern_node(SourceKey::Inter(v), bytes, meter, limits)
                    }
                }
            }
            C::ObjectUnionOf(cs) => {
                let mut kids = TrackedU32Vec::new(meter);
                for c in cs {
                    let id = self.lower_expr(c, class_id, proj_pos, ops, meter, limits)?;
                    if id == Self::top_id() {
                        return Ok(Self::top_id());
                    }
                    if id == Self::bottom_id() {
                        continue;
                    }
                    if let SourceKey::Union(sub) = &self.nodes[id as usize] {
                        kids.extend_from_slice(sub, limits)?;
                    } else {
                        kids.push(id, limits)?;
                    }
                }
                kids.sort_dedup();
                match kids.len() {
                    0 => Ok(Self::bottom_id()),
                    1 => Ok(kids.first()),
                    _ => {
                        let (v, bytes) = kids.into_inner();
                        self.intern_node(SourceKey::Union(v), bytes, meter, limits)
                    }
                }
            }
            _ => unreachable!("positive def body already validated"),
        }
    }

    fn proxy_class(id: u32) -> Class {
        Class::new(format!("{PROJ_PREFIX}L:{id}"))
    }

    fn proxy_class_len(id: u32) -> usize {
        PROJ_PREFIX.len() + 2 + decimal_len(id)
    }

    fn proxy_ce(&self, id: u32, all_classes: &[Class]) -> C {
        match &self.nodes[id as usize] {
            SourceKey::Top => C::Class(Class::thing()),
            SourceKey::Bottom => C::Class(Class::nothing()),
            SourceKey::CoreClass(cid) => C::Class(all_classes[*cid as usize].clone()),
            _ => {
                debug_assert!(self.needs_proxy[id as usize]);
                C::Class(Self::proxy_class(id))
            }
        }
    }

    fn proxy_ce_heap_bytes(&self, id: u32, all_classes: &[Class]) -> usize {
        match &self.nodes[id as usize] {
            SourceKey::Top => vocab::OWL_THING.len(),
            SourceKey::Bottom => vocab::OWL_NOTHING.len(),
            SourceKey::CoreClass(cid) => all_classes[*cid as usize].as_str().len(),
            _ => Self::proxy_class_len(id),
        }
    }
}

/// Aggregated statistics across core + probe component runs.
#[derive(Default)]
struct AggStats {
    /// The certified core stays charged to its component guard while
    /// target and source extensions use its named consequences.
    core: Option<Taxonomy>,
    index: Duration,
    saturation: Duration,
    marking: Duration,
    taxonomy: Duration,
    conclusions: usize,
    dl_work: usize,
    dl_contexts: usize,
    dl_stored: usize,
    clauses: usize,
    dl_tests: usize,
    dl_tests_held: usize,
    dl_testing: Duration,
    bounds_runs: usize,
    bounds_settled: usize,
    bounds_guarded: usize,
    bounds_split: usize,
    bounds_tableau: usize,
    bounds_certified: bool,
    horn_deferred: bool,
    conjunctions: usize,
    contexts: usize,
}

impl AggStats {
    fn absorb(&mut self, s: &Stats) {
        self.index += s.index;
        self.saturation += s.saturation;
        self.marking += s.marking;
        self.taxonomy += s.taxonomy;
        self.conclusions = self.conclusions.saturating_add(s.conclusions);
        self.dl_work = self.dl_work.saturating_add(s.dl_work);
        self.dl_contexts = self.dl_contexts.saturating_add(s.dl_contexts);
        self.dl_stored = self.dl_stored.saturating_add(s.dl_stored);
        self.clauses = self.clauses.saturating_add(s.clauses);
        self.dl_tests = self.dl_tests.saturating_add(s.dl_tests);
        self.dl_tests_held = self.dl_tests_held.max(s.dl_tests_held);
        self.dl_testing += s.dl_testing;
        self.bounds_runs = self.bounds_runs.saturating_add(s.bounds_runs);
        self.bounds_settled = self.bounds_settled.saturating_add(s.bounds_settled);
        self.bounds_guarded = self.bounds_guarded.saturating_add(s.bounds_guarded);
        self.bounds_split = self.bounds_split.saturating_add(s.bounds_split);
        self.bounds_tableau = self.bounds_tableau.saturating_add(s.bounds_tableau);
        self.bounds_certified |= s.bounds_certified;
        self.horn_deferred |= s.horn_deferred;
        self.conjunctions = self.conjunctions.max(s.conjunctions);
        self.contexts = self.contexts.max(s.contexts);
    }
}

/// Completed component state held together with its live outer-meter reservation so
/// subsequent allocations (role capture, core hierarchy extraction, probe row extraction)
/// are admitted on top of the live component until it drops.
struct LiveComponent<'a, 'm> {
    sat: Box<Saturation>,
    consistent: bool,
    tax: Taxonomy,
    stats: Box<Stats>,
    guard: MeterGuard<'a, 'm>,
}

enum ComponentOutcome<'a, 'm> {
    Complete(LiveComponent<'a, 'm>),
    Memory,
    Declined,
}

impl ComponentOutcome<'_, '_> {
    fn charged_bytes(&self) -> usize {
        match self {
            ComponentOutcome::Complete(comp) => comp.guard.bytes(),
            ComponentOutcome::Memory | ComponentOutcome::Declined => 0,
        }
    }
}

/// Runs one self-contained component (core or probe) through `Saturation::run_with`,
/// preventing re-entry into `definition_projection` while allowing bounds certificates.
/// Negative answers are accepted ONLY when the component is complete (`excluded.is_empty()`,
/// `partial.is_none()`, `!rooted_declined`).
fn run_component<'a, 'm>(
    probes: Option<(Probes, Option<&Taxonomy>)>,
    base: &[&K],
    extra: &[K],
    session: &Session<'_>,
    meter: &'a Meter<'m>,
    retained: usize,
) -> Result<ComponentOutcome<'a, 'm>, Error> {
    let limits = session.limits;
    poll(limits)?;
    let len = base.len() + extra.len();
    let ref_bytes = len.saturating_mul(std::mem::size_of::<&K>());
    let sat_bytes = Interner::EMPTY_INIT_BYTES + std::mem::size_of::<Saturation>();
    if !meter.grow(ref_bytes.saturating_add(sat_bytes)) {
        return Ok(ComponentOutcome::Memory);
    }
    let mut refs: Vec<&K> = Vec::with_capacity(len);
    refs.extend_from_slice(base);
    refs.extend(extra.iter());
    let beside = retained
        .saturating_sub(session.held)
        .saturating_add(meter.mark());
    let base_held = session.held.saturating_add(beside);
    let mut fresh = Saturation::new();
    fresh.no_projection = true;
    let probe = if let Some((kind, core)) = probes
        && bounds::enabled(limits)
        && limits.dl_work.is_none()
        && limits.dl_attempt_work.is_none()
        && limits.dl_attempt_width.is_none()
    {
        let probe_session = Session {
            limits,
            admitted: session.admitted,
            held: base_held,
            peak: session.peak.clone(),
            defer: session.defer.clone(),
        };
        let attempt = bounds::probe_batch(&mut fresh, &refs, &probe_session, kind, core);
        session
            .peak
            .set(session.peak.get().max(probe_session.peak.get()));
        match attempt {
            Ok(result) => result,
            Err(Error::Memory { .. }) => None,
            Err(e) => return Err(e),
        }
    } else {
        None
    };
    if matches!(probes, Some((Probes::Joint, _))) && probe.is_none() {
        return Ok(ComponentOutcome::Declined);
    }
    let ran = match probe {
        Some((ok, tax, stats)) => Ok((ok, Some(tax), stats)),
        None => {
            // A declined probe can have paid for storage. Carry that
            // admission into the full attempt just as across batches.
            let credit = session.admitted.load(Ordering::Relaxed);
            fresh.run_with(&refs, None, base_held, credit, limits, true)
        }
    };
    if limits.charge.is_some() {
        session
            .admitted
            .fetch_max(fresh.last_paid, Ordering::Relaxed);
    }
    session
        .peak
        .set(session.peak.get().max(fresh.accepted_peak));
    drop(refs);
    meter.free(ref_bytes.saturating_add(sat_bytes));
    match ran {
        Ok((ok, Some(tax), stats))
            if fresh.excluded.is_empty() && fresh.partial.is_none() && !fresh.rooted_declined =>
        {
            session.peak.set(session.peak.get().max(stats.peak_memory));
            let live_retained = if fresh.split_answer.is_some() || fresh.index.is_some() {
                fresh
                    .retained_bytes(0, 0, 0)
                    .saturating_add(tax.estimated_bytes())
            } else {
                tax.estimated_bytes()
            };
            let component_bytes = stats
                .memory
                .saturating_sub(base_held)
                .max(live_retained)
                .saturating_add(std::mem::size_of::<Saturation>())
                .saturating_add(std::mem::size_of::<Stats>());
            let Some(guard) = MeterGuard::admit(meter, component_bytes) else {
                return Ok(ComponentOutcome::Memory);
            };
            Ok(ComponentOutcome::Complete(LiveComponent {
                sat: Box::new(fresh),
                consistent: ok,
                tax,
                stats: Box::new(stats),
                guard,
            }))
        }
        Ok(_) | Err(Error::Incomplete(_)) => Ok(ComponentOutcome::Declined),
        Err(Error::Memory { .. }) => Ok(ComponentOutcome::Memory),
        Err(e) => Err(e),
    }
}

/// Intersects two sorted deduplicated `u32` slices into a newly allocated sorted `Vec<u32>`,
/// admitting vector growth through `meter` and polling `limits` cooperatively.
fn intersect_sorted_admitted(
    a: &[u32],
    b: &[u32],
    meter: &Meter<'_>,
    limits: &Limits,
) -> Result<Vec<u32>, Error> {
    let mut out = Vec::new();
    let (mut i, mut j) = (0, 0);
    let mut ops = 0usize;
    while i < a.len() && j < b.len() {
        ops += 1;
        if ops.is_multiple_of(POLL_STEP) {
            poll(limits)?;
        }
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => {
                admit(meter.push(&mut out, a[i]), limits)?;
                i += 1;
                j += 1;
            }
        }
    }
    Ok(out)
}

/// Emits target proxy axioms for a closed set of `TargetId`s (in ascending bottom-up order),
/// pre-admitting each axiom's heap bytes and `out` growth (with moving-buffer overlap) before
/// allocation. Returns `Ok(false)` on memory refusal so the caller can partition the batch.
fn emit_target_axioms(
    dag: &TargetDag,
    ids: &[u32],
    all_classes: &[Class],
    out: &mut Vec<K>,
    meter: &Meter<'_>,
    limits: &Limits,
) -> Result<bool, Error> {
    let mut ops = 0usize;
    for &t in ids {
        ops += 1;
        if ops.is_multiple_of(POLL_STEP) {
            poll(limits)?;
        }
        let rt_len = TargetDag::proxy_class_len(t);
        if !meter.grow(rt_len) {
            return Ok(false);
        }
        let decl = K::Declaration(Entity::Class(TargetDag::proxy_class(t)));
        if !meter.push(out, decl) {
            return Ok(false);
        }
        match &dag.nodes[t as usize] {
            TargetKey::Exist(prop, child) => {
                let heap = prop
                    .named()
                    .as_str()
                    .len()
                    .saturating_add(std::mem::size_of::<C>())
                    .saturating_add(dag.proxy_ce_heap_bytes(*child, all_classes))
                    .saturating_add(rt_len);
                if !meter.grow(heap) {
                    return Ok(false);
                }
                let ax = K::SubClassOf(
                    C::ObjectSomeValuesFrom(
                        prop.clone(),
                        Box::new(dag.proxy_ce(*child, all_classes)),
                    ),
                    C::Class(TargetDag::proxy_class(t)),
                );
                if !meter.push(out, ax) {
                    return Ok(false);
                }
            }
            TargetKey::Union(kids) => {
                for &k in kids {
                    ops += 1;
                    if ops.is_multiple_of(POLL_STEP) {
                        poll(limits)?;
                    }
                    let heap = dag
                        .proxy_ce_heap_bytes(k, all_classes)
                        .saturating_add(rt_len);
                    if !meter.grow(heap) {
                        return Ok(false);
                    }
                    let ax = K::SubClassOf(
                        dag.proxy_ce(k, all_classes),
                        C::Class(TargetDag::proxy_class(t)),
                    );
                    if !meter.push(out, ax) {
                        return Ok(false);
                    }
                }
            }
            TargetKey::Inter(kids) => {
                let mut ce_sum = 0usize;
                for &k in kids {
                    ops += 1;
                    if ops.is_multiple_of(POLL_STEP) {
                        poll(limits)?;
                    }
                    ce_sum = ce_sum.saturating_add(dag.proxy_ce_heap_bytes(k, all_classes));
                }
                let heap = dl_reduce::btree_set_bytes::<C>(kids.len())
                    .saturating_add(ce_sum)
                    .saturating_add(rt_len);
                if !meter.grow(heap) {
                    return Ok(false);
                }
                let mut exprs = std::collections::BTreeSet::new();
                for &k in kids {
                    ops += 1;
                    if ops.is_multiple_of(POLL_STEP) {
                        poll(limits)?;
                    }
                    exprs.insert(dag.proxy_ce(k, all_classes));
                }
                let ax = K::SubClassOf(
                    C::ObjectIntersectionOf(exprs),
                    C::Class(TargetDag::proxy_class(t)),
                );
                if !meter.push(out, ax) {
                    return Ok(false);
                }
            }
            TargetKey::Top | TargetKey::Bottom | TargetKey::CoreClass(_) => {}
        }
    }
    Ok(true)
}

/// Computes the downward dependency closure of target proxy IDs in `batch`, sorted ascending.
/// Returns `Ok(None)` on memory refusal so the caller can partition.
fn close_target_proxies(
    dag: &TargetDag,
    batch: &[u32],
    meter: &Meter<'_>,
    limits: &Limits,
) -> Result<Option<Vec<u32>>, Error> {
    let scope = MeterScope::new(meter);
    let mut seen: Vec<bool> = Vec::new();
    if !meter.resize_vec(&mut seen, dag.nodes.len(), false) {
        return Ok(None);
    }
    let mut stack: Vec<u32> = Vec::new();
    let mut ops = 0usize;
    for &t in batch {
        ops += 1;
        if ops.is_multiple_of(POLL_STEP) {
            poll(limits)?;
        }
        if dag.needs_proxy[t as usize] && !seen[t as usize] {
            seen[t as usize] = true;
            if !meter.push(&mut stack, t) {
                return Ok(None);
            }
        }
    }
    while let Some(u) = stack.pop() {
        ops += 1;
        if ops.is_multiple_of(POLL_STEP) {
            poll(limits)?;
        }
        match &dag.nodes[u as usize] {
            TargetKey::Exist(_, ch) => {
                if dag.needs_proxy[*ch as usize] && !seen[*ch as usize] {
                    seen[*ch as usize] = true;
                    if !meter.push(&mut stack, *ch) {
                        return Ok(None);
                    }
                }
            }
            TargetKey::Inter(kids) | TargetKey::Union(kids) => {
                for &ch in kids {
                    ops += 1;
                    if ops.is_multiple_of(POLL_STEP) {
                        poll(limits)?;
                    }
                    if dag.needs_proxy[ch as usize] && !seen[ch as usize] {
                        seen[ch as usize] = true;
                        if !meter.push(&mut stack, ch) {
                            return Ok(None);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    let mut out: Vec<u32> = Vec::new();
    for (i, &b) in seen.iter().enumerate() {
        if i.is_multiple_of(POLL_STEP) {
            poll(limits)?;
        }
        if b && !meter.push(&mut out, i as u32) {
            return Ok(None);
        }
    }
    let kept = vec_bytes(&out);
    drop((seen, stack));
    scope.settle(0, kept);
    Ok(Some(out))
}

/// Computes the downward dependency closure of source proxy IDs in `batch`, sorted ascending.
/// Returns `Ok(None)` on memory refusal so the caller can partition.
fn close_source_proxies(
    dag: &SourceDag,
    batch: &[u32],
    meter: &Meter<'_>,
    limits: &Limits,
) -> Result<Option<Vec<u32>>, Error> {
    let scope = MeterScope::new(meter);
    let mut seen: Vec<bool> = Vec::new();
    if !meter.resize_vec(&mut seen, dag.nodes.len(), false) {
        return Ok(None);
    }
    let mut stack: Vec<u32> = Vec::new();
    let mut ops = 0usize;
    for &s in batch {
        ops += 1;
        if ops.is_multiple_of(POLL_STEP) {
            poll(limits)?;
        }
        if dag.needs_proxy[s as usize] && !seen[s as usize] {
            seen[s as usize] = true;
            if !meter.push(&mut stack, s) {
                return Ok(None);
            }
        }
    }
    while let Some(u) = stack.pop() {
        ops += 1;
        if ops.is_multiple_of(POLL_STEP) {
            poll(limits)?;
        }
        match &dag.nodes[u as usize] {
            SourceKey::Exist(_, ch) => {
                if dag.needs_proxy[*ch as usize] && !seen[*ch as usize] {
                    seen[*ch as usize] = true;
                    if !meter.push(&mut stack, *ch) {
                        return Ok(None);
                    }
                }
            }
            SourceKey::Inter(kids) | SourceKey::Union(kids) => {
                for &ch in kids {
                    ops += 1;
                    if ops.is_multiple_of(POLL_STEP) {
                        poll(limits)?;
                    }
                    if dag.needs_proxy[ch as usize] && !seen[ch as usize] {
                        seen[ch as usize] = true;
                        if !meter.push(&mut stack, ch) {
                            return Ok(None);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    let mut out: Vec<u32> = Vec::new();
    for (i, &b) in seen.iter().enumerate() {
        if i.is_multiple_of(POLL_STEP) {
            poll(limits)?;
        }
        if b && !meter.push(&mut out, i as u32) {
            return Ok(None);
        }
    }
    let kept = vec_bytes(&out);
    drop((seen, stack));
    scope.settle(0, kept);
    Ok(Some(out))
}

/// Emits source proxy axioms for a closed set of `SourceId`s (in ascending bottom-up order),
/// pre-admitting each axiom's heap bytes and `out` growth before allocation.
fn emit_source_axioms(
    dag: &SourceDag,
    ids: &[u32],
    all_classes: &[Class],
    out: &mut Vec<K>,
    meter: &Meter<'_>,
    limits: &Limits,
) -> Result<bool, Error> {
    let mut ops = 0usize;
    for &s in ids {
        ops += 1;
        if ops.is_multiple_of(POLL_STEP) {
            poll(limits)?;
        }
        let ls_len = SourceDag::proxy_class_len(s);
        if !meter.grow(ls_len) {
            return Ok(false);
        }
        let decl = K::Declaration(Entity::Class(SourceDag::proxy_class(s)));
        if !meter.push(out, decl) {
            return Ok(false);
        }
        match &dag.nodes[s as usize] {
            SourceKey::Exist(prop, child) => {
                let heap = ls_len
                    .saturating_add(prop.named().as_str().len())
                    .saturating_add(std::mem::size_of::<C>())
                    .saturating_add(dag.proxy_ce_heap_bytes(*child, all_classes));
                if !meter.grow(heap) {
                    return Ok(false);
                }
                let ax = K::SubClassOf(
                    C::Class(SourceDag::proxy_class(s)),
                    C::ObjectSomeValuesFrom(
                        prop.clone(),
                        Box::new(dag.proxy_ce(*child, all_classes)),
                    ),
                );
                if !meter.push(out, ax) {
                    return Ok(false);
                }
            }
            SourceKey::Inter(kids) => {
                for &k in kids {
                    ops += 1;
                    if ops.is_multiple_of(POLL_STEP) {
                        poll(limits)?;
                    }
                    let heap = ls_len.saturating_add(dag.proxy_ce_heap_bytes(k, all_classes));
                    if !meter.grow(heap) {
                        return Ok(false);
                    }
                    let ax = K::SubClassOf(
                        C::Class(SourceDag::proxy_class(s)),
                        dag.proxy_ce(k, all_classes),
                    );
                    if !meter.push(out, ax) {
                        return Ok(false);
                    }
                }
            }
            SourceKey::Union(kids) => {
                let mut ce_sum = 0usize;
                for &k in kids {
                    ops += 1;
                    if ops.is_multiple_of(POLL_STEP) {
                        poll(limits)?;
                    }
                    ce_sum = ce_sum.saturating_add(dag.proxy_ce_heap_bytes(k, all_classes));
                }
                let heap = ls_len
                    .saturating_add(dl_reduce::btree_set_bytes::<C>(kids.len()))
                    .saturating_add(ce_sum);
                if !meter.grow(heap) {
                    return Ok(false);
                }
                let mut exprs = std::collections::BTreeSet::new();
                for &k in kids {
                    ops += 1;
                    if ops.is_multiple_of(POLL_STEP) {
                        poll(limits)?;
                    }
                    exprs.insert(dag.proxy_ce(k, all_classes));
                }
                let ax =
                    K::SubClassOf(C::Class(SourceDag::proxy_class(s)), C::ObjectUnionOf(exprs));
                if !meter.push(out, ax) {
                    return Ok(false);
                }
            }
            SourceKey::Top | SourceKey::Bottom | SourceKey::CoreClass(_) => {}
        }
    }
    Ok(true)
}

/// Simplified target representation under a module signature `(Σ_classes, Σ_roles)`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum SimpNode {
    Top,
    Bottom,
    CoreClass(u32),
    Exist(OPE, u32),
    Inter(Vec<u32>),
    Union(Vec<u32>),
}

fn simp_node_clone_bytes(node: &SimpNode) -> usize {
    match node {
        SimpNode::Top | SimpNode::Bottom | SimpNode::CoreClass(_) => 0,
        SimpNode::Exist(prop, _) => prop.named().as_str().len(),
        SimpNode::Inter(v) | SimpNode::Union(v) => {
            v.len().saturating_mul(std::mem::size_of::<u32>())
        }
    }
}

fn simp_node_owned_bytes(node: &SimpNode) -> usize {
    match node {
        SimpNode::Top | SimpNode::Bottom | SimpNode::CoreClass(_) => 0,
        SimpNode::Exist(prop, _) => prop.named().as_str().len(),
        SimpNode::Inter(v) | SimpNode::Union(v) => vec_bytes(v),
    }
}

struct SimplifiedTargets {
    nodes: Vec<SimpNode>,
    needs_proxy: Vec<bool>,
    /// Mapping from original `TargetId` to simplified `SimpId`.
    orig_to_simp: Vec<u32>,
}

impl SimplifiedTargets {
    #[allow(clippy::too_many_arguments)]
    fn intern_node(
        nodes: &mut Vec<SimpNode>,
        needs_proxy: &mut Vec<bool>,
        intern: &mut FxHashMap<SimpNode, u32>,
        intern_table_bytes: &mut usize,
        n: SimpNode,
        n_already_admitted: usize,
        meter: &Meter<'_>,
        limits: &Limits,
    ) -> Result<u32, Error> {
        if let Some(&id) = intern.get(&n) {
            drop(n);
            meter.free(n_already_admitted);
            return Ok(id);
        }
        let id = nodes.len() as u32;
        let auto = matches!(n, SimpNode::Exist(..) | SimpNode::Union(_));
        let clone_bytes = simp_node_clone_bytes(&n);
        if !meter.grow(clone_bytes) {
            drop(n);
            meter.free(n_already_admitted);
            return Err(mem_err(limits));
        }
        let node_copy = n.clone();
        let actual_clone = simp_node_owned_bytes(&node_copy);
        if actual_clone > clone_bytes && !meter.grow(actual_clone - clone_bytes) {
            drop(node_copy);
            drop(n);
            meter.free(clone_bytes.saturating_add(n_already_admitted));
            return Err(mem_err(limits));
        }
        if !meter.push(nodes, node_copy) {
            drop(n);
            meter.free(
                actual_clone
                    .max(clone_bytes)
                    .saturating_add(n_already_admitted),
            );
            return Err(mem_err(limits));
        }
        if !meter.push(needs_proxy, auto) {
            drop(n);
            meter.free(n_already_admitted);
            return Err(mem_err(limits));
        }
        if let Err(e) = hash_map_insert_admitted(meter, intern, intern_table_bytes, n, id, limits) {
            meter.free(n_already_admitted);
            return Err(e);
        }
        Ok(id)
    }

    fn build(
        dag: &TargetDag,
        sig_classes: &[bool],
        sig_roles: &FxHashSet<&str>,
        meter: &Meter<'_>,
        limits: &Limits,
    ) -> Result<Self, Error> {
        let scope = MeterScope::new(meter);
        let mut nodes: Vec<SimpNode> = Vec::new();
        let mut needs_proxy: Vec<bool> = Vec::new();
        let mut intern: FxHashMap<SimpNode, u32> = FxHashMap::default();
        let mut intern_table_bytes = 0usize;
        let top = Self::intern_node(
            &mut nodes,
            &mut needs_proxy,
            &mut intern,
            &mut intern_table_bytes,
            SimpNode::Top,
            0,
            meter,
            limits,
        )?;
        let bot = Self::intern_node(
            &mut nodes,
            &mut needs_proxy,
            &mut intern,
            &mut intern_table_bytes,
            SimpNode::Bottom,
            0,
            meter,
            limits,
        )?;
        let mut orig_to_simp = vec_filled_admitted(meter, dag.nodes.len(), bot, limits)?;
        let mut ops = 0usize;
        for (i, key) in dag.nodes.iter().enumerate() {
            ops += 1;
            if ops.is_multiple_of(POLL_STEP) {
                poll(limits)?;
            }
            let sid = match key {
                TargetKey::Top => top,
                TargetKey::Bottom => bot,
                TargetKey::CoreClass(cid) => {
                    if sig_classes[*cid as usize] {
                        Self::intern_node(
                            &mut nodes,
                            &mut needs_proxy,
                            &mut intern,
                            &mut intern_table_bytes,
                            SimpNode::CoreClass(*cid),
                            0,
                            meter,
                            limits,
                        )?
                    } else {
                        bot
                    }
                }
                TargetKey::Exist(prop, ch) => {
                    if !sig_roles.contains(prop.named().as_str()) {
                        bot
                    } else {
                        let sch = orig_to_simp[*ch as usize];
                        if sch == bot {
                            bot
                        } else {
                            if matches!(nodes[sch as usize], SimpNode::Inter(_)) {
                                needs_proxy[sch as usize] = true;
                            }
                            let prop_bytes = prop.named().as_str().len();
                            admit(meter.grow(prop_bytes), limits)?;
                            Self::intern_node(
                                &mut nodes,
                                &mut needs_proxy,
                                &mut intern,
                                &mut intern_table_bytes,
                                SimpNode::Exist(prop.clone(), sch),
                                prop_bytes,
                                meter,
                                limits,
                            )?
                        }
                    }
                }
                TargetKey::Inter(kids) => {
                    let mut skids = TrackedU32Vec::new(meter);
                    let mut hit_bot = false;
                    for &k in kids {
                        ops += 1;
                        if ops.is_multiple_of(POLL_STEP) {
                            poll(limits)?;
                        }
                        let sk = orig_to_simp[k as usize];
                        if sk == bot {
                            hit_bot = true;
                            break;
                        }
                        if sk == top {
                            continue;
                        }
                        if let SimpNode::Inter(sub) = &nodes[sk as usize] {
                            skids.extend_from_slice(sub, limits)?;
                        } else {
                            skids.push(sk, limits)?;
                        }
                    }
                    if hit_bot {
                        bot
                    } else {
                        skids.sort_dedup();
                        match skids.len() {
                            0 => top,
                            1 => skids.first(),
                            _ => {
                                let (v, v_bytes) = skids.into_inner();
                                let sid = Self::intern_node(
                                    &mut nodes,
                                    &mut needs_proxy,
                                    &mut intern,
                                    &mut intern_table_bytes,
                                    SimpNode::Inter(v),
                                    v_bytes,
                                    meter,
                                    limits,
                                )?;
                                // Preserve proxy requirement when the original Inter needed one.
                                if dag.needs_proxy[i] {
                                    needs_proxy[sid as usize] = true;
                                }
                                sid
                            }
                        }
                    }
                }
                TargetKey::Union(kids) => {
                    let mut skids = TrackedU32Vec::new(meter);
                    let mut hit_top = false;
                    for &k in kids {
                        ops += 1;
                        if ops.is_multiple_of(POLL_STEP) {
                            poll(limits)?;
                        }
                        let sk = orig_to_simp[k as usize];
                        if sk == top {
                            hit_top = true;
                            break;
                        }
                        if sk == bot {
                            continue;
                        }
                        if let SimpNode::Union(sub) = &nodes[sk as usize] {
                            skids.extend_from_slice(sub, limits)?;
                        } else {
                            skids.push(sk, limits)?;
                        }
                    }
                    if hit_top {
                        top
                    } else {
                        skids.sort_dedup();
                        match skids.len() {
                            0 => bot,
                            1 => skids.first(),
                            _ => {
                                let (v, v_bytes) = skids.into_inner();
                                for (vi, &sk) in v.iter().enumerate() {
                                    if vi.is_multiple_of(POLL_STEP) {
                                        poll(limits)?;
                                    }
                                    if matches!(nodes[sk as usize], SimpNode::Inter(_)) {
                                        needs_proxy[sk as usize] = true;
                                    }
                                }
                                Self::intern_node(
                                    &mut nodes,
                                    &mut needs_proxy,
                                    &mut intern,
                                    &mut intern_table_bytes,
                                    SimpNode::Union(v),
                                    v_bytes,
                                    meter,
                                    limits,
                                )?
                            }
                        }
                    }
                }
            };
            orig_to_simp[i] = sid;
        }
        drop(intern);
        let kept_bytes = vec_bytes(&nodes)
            .saturating_add(nodes.iter().map(simp_node_owned_bytes).sum::<usize>())
            .saturating_add(vec_bytes(&needs_proxy))
            .saturating_add(vec_bytes(&orig_to_simp));
        scope.settle(0, kept_bytes);
        Ok(Self {
            nodes,
            needs_proxy,
            orig_to_simp,
        })
    }

    fn proxy_class(sid: u32) -> Class {
        Class::new(format!("{PROJ_PREFIX}S:{sid}"))
    }

    fn proxy_class_len(sid: u32) -> usize {
        PROJ_PREFIX.len() + 2 + decimal_len(sid)
    }

    fn ce(&self, sid: u32, all_classes: &[Class]) -> C {
        match &self.nodes[sid as usize] {
            SimpNode::Top => C::Class(Class::thing()),
            SimpNode::Bottom => C::Class(Class::nothing()),
            SimpNode::CoreClass(cid) => C::Class(all_classes[*cid as usize].clone()),
            _ => C::Class(Self::proxy_class(sid)),
        }
    }

    fn ce_heap_bytes(&self, sid: u32, all_classes: &[Class]) -> usize {
        match &self.nodes[sid as usize] {
            SimpNode::Top => vocab::OWL_THING.len(),
            SimpNode::Bottom => vocab::OWL_NOTHING.len(),
            SimpNode::CoreClass(cid) => all_classes[*cid as usize].as_str().len(),
            _ => Self::proxy_class_len(sid),
        }
    }

    fn close_proxies(
        &self,
        batch: &[u32],
        meter: &Meter<'_>,
        limits: &Limits,
    ) -> Result<Option<Vec<u32>>, Error> {
        let scope = MeterScope::new(meter);
        let mut seen: Vec<bool> = Vec::new();
        if !meter.resize_vec(&mut seen, self.nodes.len(), false) {
            return Ok(None);
        }
        let mut stack: Vec<u32> = Vec::new();
        let mut ops = 0usize;
        for &s in batch {
            ops += 1;
            if ops.is_multiple_of(POLL_STEP) {
                poll(limits)?;
            }
            if self.needs_proxy[s as usize] && !seen[s as usize] {
                seen[s as usize] = true;
                if !meter.push(&mut stack, s) {
                    return Ok(None);
                }
            }
        }
        while let Some(u) = stack.pop() {
            ops += 1;
            if ops.is_multiple_of(POLL_STEP) {
                poll(limits)?;
            }
            match &self.nodes[u as usize] {
                SimpNode::Exist(_, ch) => {
                    if self.needs_proxy[*ch as usize] && !seen[*ch as usize] {
                        seen[*ch as usize] = true;
                        if !meter.push(&mut stack, *ch) {
                            return Ok(None);
                        }
                    }
                }
                SimpNode::Inter(kids) | SimpNode::Union(kids) => {
                    for &ch in kids {
                        ops += 1;
                        if ops.is_multiple_of(POLL_STEP) {
                            poll(limits)?;
                        }
                        if self.needs_proxy[ch as usize] && !seen[ch as usize] {
                            seen[ch as usize] = true;
                            if !meter.push(&mut stack, ch) {
                                return Ok(None);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        let mut out: Vec<u32> = Vec::new();
        for (i, &b) in seen.iter().enumerate() {
            if i.is_multiple_of(POLL_STEP) {
                poll(limits)?;
            }
            if b && !meter.push(&mut out, i as u32) {
                return Ok(None);
            }
        }
        let kept = vec_bytes(&out);
        drop((seen, stack));
        scope.settle(0, kept);
        Ok(Some(out))
    }

    fn emit_axioms(
        &self,
        ids: &[u32],
        all_classes: &[Class],
        out: &mut Vec<K>,
        meter: &Meter<'_>,
        limits: &Limits,
    ) -> Result<bool, Error> {
        let mut ops = 0usize;
        for &sid in ids {
            ops += 1;
            if ops.is_multiple_of(POLL_STEP) {
                poll(limits)?;
            }
            let rs_len = Self::proxy_class_len(sid);
            if !meter.grow(rs_len) {
                return Ok(false);
            }
            let decl = K::Declaration(Entity::Class(Self::proxy_class(sid)));
            if !meter.push(out, decl) {
                return Ok(false);
            }
            match &self.nodes[sid as usize] {
                SimpNode::Exist(prop, ch) => {
                    let heap = prop
                        .named()
                        .as_str()
                        .len()
                        .saturating_add(std::mem::size_of::<C>())
                        .saturating_add(self.ce_heap_bytes(*ch, all_classes))
                        .saturating_add(rs_len);
                    if !meter.grow(heap) {
                        return Ok(false);
                    }
                    let ax = K::SubClassOf(
                        C::ObjectSomeValuesFrom(prop.clone(), Box::new(self.ce(*ch, all_classes))),
                        C::Class(Self::proxy_class(sid)),
                    );
                    if !meter.push(out, ax) {
                        return Ok(false);
                    }
                }
                SimpNode::Union(kids) => {
                    for &k in kids {
                        ops += 1;
                        if ops.is_multiple_of(POLL_STEP) {
                            poll(limits)?;
                        }
                        let heap = self.ce_heap_bytes(k, all_classes).saturating_add(rs_len);
                        if !meter.grow(heap) {
                            return Ok(false);
                        }
                        let ax = K::SubClassOf(
                            self.ce(k, all_classes),
                            C::Class(Self::proxy_class(sid)),
                        );
                        if !meter.push(out, ax) {
                            return Ok(false);
                        }
                    }
                }
                SimpNode::Inter(kids) => {
                    let mut ce_sum = 0usize;
                    for &k in kids {
                        ops += 1;
                        if ops.is_multiple_of(POLL_STEP) {
                            poll(limits)?;
                        }
                        ce_sum = ce_sum.saturating_add(self.ce_heap_bytes(k, all_classes));
                    }
                    let heap = dl_reduce::btree_set_bytes::<C>(kids.len())
                        .saturating_add(ce_sum)
                        .saturating_add(rs_len);
                    if !meter.grow(heap) {
                        return Ok(false);
                    }
                    let mut exprs = std::collections::BTreeSet::new();
                    for &k in kids {
                        ops += 1;
                        if ops.is_multiple_of(POLL_STEP) {
                            poll(limits)?;
                        }
                        exprs.insert(self.ce(k, all_classes));
                    }
                    let ax = K::SubClassOf(
                        C::ObjectIntersectionOf(exprs),
                        C::Class(Self::proxy_class(sid)),
                    );
                    if !meter.push(out, ax) {
                        return Ok(false);
                    }
                }
                _ => {}
            }
        }
        Ok(true)
    }
}

/// Runs core → target probe batches, partitioning only on memory refusal.
#[allow(clippy::too_many_arguments)]
fn run_target_batches(
    core_rows: &[&K],
    target_dag: &TargetDag,
    batch: &[u32],
    all_classes: &[Class],
    class_id: &FxHashMap<&str, u32>,
    ind_id: &FxHashMap<&str, u32>,
    track_inds: bool,
    target_is_top: &mut [bool],
    target_core_cols: &mut [Vec<u32>],
    target_ind_cols: &mut [Vec<u32>],
    agg: &mut AggStats,
    session: &Session<'_>,
    meter: &Meter<'_>,
    retained: usize,
) -> Result<bool, Error> {
    if batch.is_empty() {
        return Ok(true);
    }
    let limits = session.limits;
    let ran = {
        let probe_scope = MeterScope::new(meter);
        match close_target_proxies(target_dag, batch, meter, limits)? {
            Some(closed) => {
                let mut extra: Vec<K> = Vec::new();
                let emitted = emit_target_axioms(
                    target_dag,
                    &closed,
                    all_classes,
                    &mut extra,
                    meter,
                    limits,
                )?;
                let out = if emitted {
                    run_component(
                        agg.core
                            .as_ref()
                            .filter(|_| !track_inds)
                            .map(|core| (Probes::Target, Some(core))),
                        core_rows,
                        &extra,
                        session,
                        meter,
                        retained,
                    )?
                } else {
                    ComponentOutcome::Memory
                };
                drop((extra, closed));
                let kept = out.charged_bytes();
                probe_scope.settle(0, kept);
                out
            }
            None => ComponentOutcome::Memory,
        }
    };
    match ran {
        ComponentOutcome::Complete(comp) => {
            let LiveComponent {
                sat: batch_sat,
                consistent,
                tax: batch_tax,
                stats,
                guard: _batch_guard,
            } = comp;
            if !consistent {
                return Ok(false);
            }
            agg.absorb(&stats);
            let dense = reconstruct::dense(&batch_tax, class_id, false, meter, limits)?;
            for (i, &t) in batch.iter().enumerate() {
                if i.is_multiple_of(POLL_STEP) {
                    poll(limits)?;
                }
                let rt = TargetDag::proxy_class(t);
                let Some(node) = batch_tax.node_of(&rt) else {
                    return Ok(false);
                };
                if node == taxonomy::TOP_NODE {
                    target_is_top[t as usize] = true;
                } else if node != taxonomy::BOTTOM_NODE {
                    let col = &mut target_core_cols[t as usize];
                    if let Some(index) = &dense {
                        let ids = index.column(node);
                        if !meter.reserve(col, ids.len()) {
                            return Ok(false);
                        }
                        col.extend_from_slice(ids);
                    } else {
                        for c in &batch_tax.node(node).classes {
                            if let Some(&cid) = class_id.get(c.as_str())
                                && !meter.push(col, cid)
                            {
                                return Ok(false);
                            }
                        }
                        let Some(descs) =
                            walk_descendants_checked(&batch_tax, node, meter, limits)?
                        else {
                            return Ok(false);
                        };
                        let descs_bytes = vec_bytes(&descs);
                        let mut ok = true;
                        'desc_loop: for (di, &desc) in descs.iter().enumerate() {
                            if di.is_multiple_of(POLL_STEP) {
                                poll(limits)?;
                            }
                            for c in &batch_tax.node(desc).classes {
                                if let Some(&cid) = class_id.get(c.as_str())
                                    && !meter.push(col, cid)
                                {
                                    ok = false;
                                    break 'desc_loop;
                                }
                            }
                        }
                        drop(descs);
                        meter.free(descs_bytes);
                        if !ok {
                            return Ok(false);
                        }
                        col.sort_unstable();
                        col.dedup();
                    }
                }
                if track_inds && let Some(desc) = batch_sat.describe(&rt) {
                    let icol = &mut target_ind_cols[t as usize];
                    for ind in &desc.instances {
                        if let Some(&iid) = ind_id.get(ind.as_str())
                            && !meter.push(icol, iid)
                        {
                            return Ok(false);
                        }
                    }
                    icol.sort_unstable();
                    icol.dedup();
                }
            }
            Ok(true)
        }
        ComponentOutcome::Memory if batch.len() > 1 => {
            let mid = batch.len() / 2;
            let ok1 = run_target_batches(
                core_rows,
                target_dag,
                &batch[..mid],
                all_classes,
                class_id,
                ind_id,
                track_inds,
                target_is_top,
                target_core_cols,
                target_ind_cols,
                agg,
                session,
                meter,
                retained,
            )?;
            if !ok1 {
                return Ok(false);
            }
            run_target_batches(
                core_rows,
                target_dag,
                &batch[mid..],
                all_classes,
                class_id,
                ind_id,
                track_inds,
                target_is_top,
                target_core_cols,
                target_ind_cols,
                agg,
                session,
                meter,
                retained,
            )
        }
        ComponentOutcome::Memory | ComponentOutcome::Declined => Ok(false),
    }
}

/// Runs one source block against its bottom-locality module and simplified surviving targets.
/// Partitions the source block (or surviving targets when a single source remains) only on
/// memory refusal.
#[allow(clippy::too_many_arguments)]
fn run_source_block(
    core_rows: &[&K],
    source_dag: &SourceDag,
    target_dag: &TargetDag,
    block: &[u32],
    all_classes: &[Class],
    class_id: &FxHashMap<&str, u32>,
    core_is_top: &[bool],
    source_unsat: &mut [bool],
    source_core_subs: &mut [Vec<u32>],
    source_target_hits: &mut [Vec<u32>],
    agg: &mut AggStats,
    session: &Session<'_>,
    meter: &Meter<'_>,
    retained: usize,
) -> Result<bool, Error> {
    if block.is_empty() {
        return Ok(true);
    }
    let limits = session.limits;
    poll(limits)?;

    // Measure bytes already held in the caller's output accumulators before this block runs so
    // we can drop all block-local scratch cleanly while keeping accumulator growth charged.
    let mut split_needed = false;
    let block_mark = meter.mark();
    let acc_bytes_before: usize = block
        .iter()
        .map(|&s| {
            vec_bytes(&source_core_subs[s as usize])
                .saturating_add(vec_bytes(&source_target_hits[s as usize]))
        })
        .sum();

    let block_result: Result<bool, Error> = (|| {
        let Some(closed_sources) = close_source_proxies(source_dag, block, meter, limits)? else {
            split_needed = true;
            return Ok(false);
        };

        // Collect full seed signature (core classes AND roles) from `closed_sources`.
        let mut seed_iris: Vec<&str> = Vec::new();
        let mut sig_classes = match vec_filled_admitted(meter, all_classes.len(), false, limits) {
            Ok(v) => v,
            Err(Error::Memory { .. }) => {
                split_needed = true;
                return Ok(false);
            }
            Err(e) => return Err(e),
        };
        let mut sig_roles: FxHashSet<&str> = FxHashSet::default();
        let mut sig_roles_bytes = 0usize;
        for (i, &s) in closed_sources.iter().enumerate() {
            if i.is_multiple_of(POLL_STEP) {
                poll(limits)?;
            }
            match &source_dag.nodes[s as usize] {
                SourceKey::CoreClass(cid) => {
                    sig_classes[*cid as usize] = true;
                    if !meter.push(&mut seed_iris, all_classes[*cid as usize].as_str()) {
                        split_needed = true;
                        return Ok(false);
                    }
                }
                SourceKey::Exist(prop, ch) => {
                    let r = prop.named().as_str();
                    match hash_set_insert_admitted(
                        meter,
                        &mut sig_roles,
                        &mut sig_roles_bytes,
                        r,
                        limits,
                    ) {
                        Ok(_) => {}
                        Err(Error::Memory { .. }) => {
                            split_needed = true;
                            return Ok(false);
                        }
                        Err(e) => return Err(e),
                    }
                    if !meter.push(&mut seed_iris, r) {
                        split_needed = true;
                        return Ok(false);
                    }
                    if let SourceKey::CoreClass(cid) = source_dag.nodes[*ch as usize] {
                        sig_classes[cid as usize] = true;
                        if !meter.push(&mut seed_iris, all_classes[cid as usize].as_str()) {
                            split_needed = true;
                            return Ok(false);
                        }
                    }
                }
                SourceKey::Inter(kids) | SourceKey::Union(kids) => {
                    for &ch in kids {
                        if let SourceKey::CoreClass(cid) = source_dag.nodes[ch as usize] {
                            sig_classes[cid as usize] = true;
                            if !meter.push(&mut seed_iris, all_classes[cid as usize].as_str()) {
                                split_needed = true;
                                return Ok(false);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        seed_iris.sort_unstable();
        seed_iris.dedup();

        // Extract bottom-locality module seeded with all source symbols (classes and roles).
        let stopped = std::cell::OnceCell::new();
        let stop = || record_stop(limits, &stopped);
        let mod_rows: Option<Vec<&K>> =
            match bottom_module_iris_refs(core_rows, &seed_iris, &stop, meter) {
                Ok(m) => m,
                Err(Stopped::Caller) => {
                    return Err(stopped.into_inner().unwrap_or(Error::Cancelled));
                }
                Err(Stopped::Memory) => None,
            };
        let module_slice: &[&K] = match &mod_rows {
            Some(m) => m.as_slice(),
            None => core_rows,
        };

        // Collect module signature (classes and object properties) union seed signature.
        for (i, &ax) in module_slice.iter().enumerate() {
            if i.is_multiple_of(POLL_STEP) {
                poll(limits)?;
            }
            let res = visit_axiom_entities(ax, &mut |e| {
                match e {
                    EntityRef::Class(c) => {
                        if let Some(&cid) = class_id.get(c.as_str()) {
                            sig_classes[cid as usize] = true;
                        }
                    }
                    EntityRef::ObjectProperty(p) => {
                        hash_set_insert_admitted(
                            meter,
                            &mut sig_roles,
                            &mut sig_roles_bytes,
                            p.as_str(),
                            limits,
                        )?;
                    }
                    _ => {}
                }
                Ok::<(), Error>(())
            });
            match res {
                Ok(()) => {}
                Err(Error::Memory { .. }) => {
                    split_needed = true;
                    return Ok(false);
                }
                Err(e) => return Err(e),
            }
        }

        // Simplify all positive target expressions under the module signature.
        let simp =
            match SimplifiedTargets::build(target_dag, &sig_classes, &sig_roles, meter, limits) {
                Ok(s) => s,
                Err(Error::Memory { .. }) => {
                    split_needed = true;
                    return Ok(false);
                }
                Err(e) => return Err(e),
            };
        // Collect surviving target proxy IDs (those simplified nodes that need a proxy and are
        // mapped to by at least one original target proxy).
        let mut surviving_simp_ids: Vec<u32> = Vec::new();
        let mut simp_to_orig_targets: FxHashMap<u32, Vec<u32>> = FxHashMap::default();
        let mut simp_map_bytes = 0usize;
        let mut always_top_targets: Vec<u32> = Vec::new();
        let mut core_class_targets: Vec<(u32, u32)> = Vec::new(); // (core_cid, orig_target_id)
        for (t_idx, &orig_needs_proxy) in target_dag.needs_proxy.iter().enumerate() {
            if t_idx.is_multiple_of(POLL_STEP) {
                poll(limits)?;
            }
            if !orig_needs_proxy {
                continue;
            }
            let sid = simp.orig_to_simp[t_idx];
            match simp.nodes[sid as usize] {
                SimpNode::Top => {
                    if !meter.push(&mut always_top_targets, t_idx as u32) {
                        split_needed = true;
                        return Ok(false);
                    }
                }
                SimpNode::Bottom => {}
                SimpNode::CoreClass(cid) => {
                    if !meter.push(&mut core_class_targets, (cid, t_idx as u32)) {
                        split_needed = true;
                        return Ok(false);
                    }
                }
                _ => {
                    if simp.needs_proxy[sid as usize] {
                        if !simp_to_orig_targets.contains_key(&sid) {
                            match hash_map_insert_admitted(
                                meter,
                                &mut simp_to_orig_targets,
                                &mut simp_map_bytes,
                                sid,
                                Vec::new(),
                                limits,
                            ) {
                                Ok(_) => {}
                                Err(Error::Memory { .. }) => {
                                    split_needed = true;
                                    return Ok(false);
                                }
                                Err(e) => return Err(e),
                            }
                        }
                        let entry = simp_to_orig_targets.get_mut(&sid).expect("inserted key");
                        if !meter.push(entry, t_idx as u32) {
                            split_needed = true;
                            return Ok(false);
                        }
                    }
                }
            }
        }
        for &sid in simp_to_orig_targets.keys() {
            if !meter.push(&mut surviving_simp_ids, sid) {
                split_needed = true;
                return Ok(false);
            }
        }
        surviving_simp_ids.sort_unstable();

        // Inner runner that solves `block` against `target_slice` of `surviving_simp_ids`.
        #[allow(clippy::too_many_arguments)]
        fn solve_with_targets(
            module_slice: &[&K],
            source_dag: &SourceDag,
            closed_sources: &[u32],
            block: &[u32],
            simp: &SimplifiedTargets,
            target_slice: &[u32],
            record_core: bool,
            simp_to_orig_targets: &FxHashMap<u32, Vec<u32>>,
            always_top_targets: &[u32],
            core_class_targets: &[(u32, u32)],
            all_classes: &[Class],
            class_id: &FxHashMap<&str, u32>,
            core_is_top: &[bool],
            source_unsat: &mut [bool],
            source_core_subs: &mut [Vec<u32>],
            source_target_hits: &mut [Vec<u32>],
            agg: &mut AggStats,
            session: &Session<'_>,
            meter: &Meter<'_>,
            retained: usize,
        ) -> Result<Option<bool>, Error> {
            let limits = session.limits;
            let ran = {
                let probe_scope = MeterScope::new(meter);
                match simp.close_proxies(target_slice, meter, limits)? {
                    Some(closed_targets) => {
                        let mut extra: Vec<K> = Vec::new();
                        let ok_src = emit_source_axioms(
                            source_dag,
                            closed_sources,
                            all_classes,
                            &mut extra,
                            meter,
                            limits,
                        )?;
                        let ok_tgt = if ok_src {
                            simp.emit_axioms(
                                &closed_targets,
                                all_classes,
                                &mut extra,
                                meter,
                                limits,
                            )?
                        } else {
                            false
                        };
                        let out = if ok_src && ok_tgt {
                            run_component(
                                agg.core.as_ref().map(|core| (Probes::Source, Some(core))),
                                module_slice,
                                &extra,
                                session,
                                meter,
                                retained,
                            )?
                        } else {
                            ComponentOutcome::Memory
                        };
                        drop((extra, closed_targets));
                        let kept = out.charged_bytes();
                        probe_scope.settle(0, kept);
                        out
                    }
                    None => ComponentOutcome::Memory,
                }
            };
            match ran {
                ComponentOutcome::Complete(comp) => {
                    let LiveComponent {
                        sat: _sat,
                        consistent,
                        tax,
                        stats,
                        guard: _probe_guard,
                    } = comp;
                    if !consistent {
                        return Ok(Some(false));
                    }
                    agg.absorb(&stats);
                    // Map simplified target proxy IRI -> simp_id for O(1) lookup while scanning.
                    let (mut simp_by_iri, simp_by_iri_table): (FxHashMap<String, u32>, usize) =
                        match hash_map_with_cap_admitted(meter, target_slice.len(), limits) {
                            Ok(v) => v,
                            Err(Error::Memory { .. }) => return Ok(None),
                            Err(e) => return Err(e),
                        };
                    let mut simp_by_iri_strings = 0usize;
                    for (i, &sid) in target_slice.iter().enumerate() {
                        if i.is_multiple_of(POLL_STEP) {
                            poll(limits)?;
                        }
                        let slen = SimplifiedTargets::proxy_class_len(sid);
                        if !meter.grow(slen) {
                            drop(simp_by_iri);
                            meter.free(simp_by_iri_table.saturating_add(simp_by_iri_strings));
                            return Ok(None);
                        }
                        let key = SimplifiedTargets::proxy_class(sid).as_str().to_owned();
                        simp_by_iri_strings = simp_by_iri_strings.saturating_add(slen);
                        simp_by_iri.insert(key, sid);
                    }
                    let cleanup_map = |map: FxHashMap<String, u32>| {
                        drop(map);
                        meter.free(simp_by_iri_table.saturating_add(simp_by_iri_strings));
                    };
                    let mut reached_core: Vec<u32> = Vec::new();
                    for (i, &s) in block.iter().enumerate() {
                        if i.is_multiple_of(POLL_STEP) {
                            poll(limits)?;
                        }
                        let ls = SourceDag::proxy_class(s);
                        let Some(node) = tax.node_of(&ls) else {
                            let rc_bytes = vec_bytes(&reached_core);
                            drop(reached_core);
                            meter.free(rc_bytes);
                            cleanup_map(simp_by_iri);
                            return Ok(Some(false));
                        };
                        if node == taxonomy::BOTTOM_NODE {
                            source_unsat[s as usize] = true;
                            continue;
                        }
                        reached_core.clear();
                        let mut visit_node = |n: usize| -> bool {
                            for c in &tax.node(n).classes {
                                let iri = c.as_str();
                                if let Some(&cid) = class_id.get(iri) {
                                    if !meter.push(&mut reached_core, cid) {
                                        return false;
                                    }
                                } else if let Some(&sid) = simp_by_iri.get(iri)
                                    && let Some(origs) = simp_to_orig_targets.get(&sid)
                                {
                                    if !meter
                                        .reserve(&mut source_target_hits[s as usize], origs.len())
                                    {
                                        return false;
                                    }
                                    source_target_hits[s as usize].extend_from_slice(origs);
                                }
                            }
                            true
                        };
                        if !visit_node(node) {
                            let rc_bytes = vec_bytes(&reached_core);
                            drop(reached_core);
                            meter.free(rc_bytes);
                            cleanup_map(simp_by_iri);
                            return Ok(None);
                        }
                        let Some(ancs) = walk_ancestors_checked(&tax, node, meter, limits)? else {
                            let rc_bytes = vec_bytes(&reached_core);
                            drop(reached_core);
                            meter.free(rc_bytes);
                            cleanup_map(simp_by_iri);
                            return Ok(None);
                        };
                        let ancs_bytes = vec_bytes(&ancs);
                        let mut ok_ancs = true;
                        for (ai, &anc) in ancs.iter().enumerate() {
                            if ai.is_multiple_of(POLL_STEP) {
                                poll(limits)?;
                            }
                            if !visit_node(anc) {
                                ok_ancs = false;
                                break;
                            }
                        }
                        drop(ancs);
                        meter.free(ancs_bytes);
                        if !ok_ancs {
                            let rc_bytes = vec_bytes(&reached_core);
                            drop(reached_core);
                            meter.free(rc_bytes);
                            cleanup_map(simp_by_iri);
                            return Ok(None);
                        }
                        if record_core {
                            reached_core.sort_unstable();
                            reached_core.dedup();
                            if !meter.reserve(&mut source_core_subs[s as usize], reached_core.len())
                            {
                                let rc_bytes = vec_bytes(&reached_core);
                                drop(reached_core);
                                meter.free(rc_bytes);
                                cleanup_map(simp_by_iri);
                                return Ok(None);
                            }
                            source_core_subs[s as usize].extend_from_slice(&reached_core);
                            if !meter.reserve(
                                &mut source_target_hits[s as usize],
                                always_top_targets.len(),
                            ) {
                                let rc_bytes = vec_bytes(&reached_core);
                                drop(reached_core);
                                meter.free(rc_bytes);
                                cleanup_map(simp_by_iri);
                                return Ok(None);
                            }
                            source_target_hits[s as usize].extend_from_slice(always_top_targets);
                            for &(cid, orig_t) in core_class_targets {
                                if (core_is_top[cid as usize]
                                    || reached_core.binary_search(&cid).is_ok())
                                    && !meter.push(&mut source_target_hits[s as usize], orig_t)
                                {
                                    let rc_bytes = vec_bytes(&reached_core);
                                    drop(reached_core);
                                    meter.free(rc_bytes);
                                    cleanup_map(simp_by_iri);
                                    return Ok(None);
                                }
                            }
                        }
                    }
                    let rc_bytes = vec_bytes(&reached_core);
                    drop(reached_core);
                    meter.free(rc_bytes);
                    cleanup_map(simp_by_iri);
                    Ok(Some(true))
                }
                ComponentOutcome::Memory => Ok(None),
                ComponentOutcome::Declined => Ok(Some(false)),
            }
        }

        let first = solve_with_targets(
            module_slice,
            source_dag,
            &closed_sources,
            block,
            &simp,
            &surviving_simp_ids,
            true,
            &simp_to_orig_targets,
            &always_top_targets,
            &core_class_targets,
            all_classes,
            class_id,
            core_is_top,
            source_unsat,
            source_core_subs,
            source_target_hits,
            agg,
            session,
            meter,
            retained,
        )?;

        match first {
            Some(res) => Ok(res),
            None if block.len() > 1 => {
                split_needed = true;
                Ok(false)
            }
            None if surviving_simp_ids.len() > 1 => {
                // Single source block still exceeded memory with all surviving targets: partition targets.
                let mut target_queue: VecDeque<(usize, usize, bool)> = VecDeque::new();
                let mid = surviving_simp_ids.len() / 2;
                target_queue.push_back((0, mid, true));
                target_queue.push_back((mid, surviving_simp_ids.len(), false));
                let mut all_ok = true;
                while let Some((lo, hi, rec_core)) = target_queue.pop_front() {
                    let res = solve_with_targets(
                        module_slice,
                        source_dag,
                        &closed_sources,
                        block,
                        &simp,
                        &surviving_simp_ids[lo..hi],
                        rec_core,
                        &simp_to_orig_targets,
                        &always_top_targets,
                        &core_class_targets,
                        all_classes,
                        class_id,
                        core_is_top,
                        source_unsat,
                        source_core_subs,
                        source_target_hits,
                        agg,
                        session,
                        meter,
                        retained,
                    )?;
                    match res {
                        Some(true) => {}
                        Some(false) => {
                            all_ok = false;
                            break;
                        }
                        None if hi - lo > 1 => {
                            let m = lo + (hi - lo) / 2;
                            target_queue.push_front((m, hi, false));
                            target_queue.push_front((lo, m, rec_core));
                        }
                        None => {
                            all_ok = false;
                            break;
                        }
                    }
                }
                Ok(all_ok)
            }
            None => Ok(false),
        }
    })();

    // Settle meter: release all block-local scratch (module, simplified targets, seed sets)
    // while retaining the exact growth of caller-owned `source_core_subs` & `source_target_hits`.
    let acc_bytes_after: usize = block
        .iter()
        .map(|&s| {
            vec_bytes(&source_core_subs[s as usize])
                .saturating_add(vec_bytes(&source_target_hits[s as usize]))
        })
        .sum();
    meter.settle(block_mark, acc_bytes_before, acc_bytes_after);

    if split_needed && block.len() > 1 {
        let mid = block.len() / 2;
        let ok1 = run_source_block(
            core_rows,
            source_dag,
            target_dag,
            &block[..mid],
            all_classes,
            class_id,
            core_is_top,
            source_unsat,
            source_core_subs,
            source_target_hits,
            agg,
            session,
            meter,
            retained,
        )?;
        if !ok1 {
            return Ok(false);
        }
        return run_source_block(
            core_rows,
            source_dag,
            target_dag,
            &block[mid..],
            all_classes,
            class_id,
            core_is_top,
            source_unsat,
            source_core_subs,
            source_target_hits,
            agg,
            session,
            meter,
            retained,
        );
    }

    block_result
}

/// Executes a budgeted taxonomy build step against `session` + `meter`.
pub(super) fn build_taxonomy_with_session<T>(
    session: &Session<'_>,
    retained: usize,
    meter: &Meter<'_>,
    f: impl FnOnce(
        &(dyn Fn() -> bool + Sync),
        &(dyn Fn(isize) -> Result<(), usize> + Sync),
    ) -> Result<T, taxonomy::Halt>,
) -> Result<Option<T>, Error> {
    let limits = session.limits;
    let stopped_flag = AtomicBool::new(false);
    let stopped_err: parking_lot::Mutex<Option<Error>> = parking_lot::Mutex::new(None);
    let stop = || -> bool {
        if stopped_flag.load(Ordering::Relaxed) {
            return true;
        }
        if let Err(e) = poll(limits) {
            stopped_flag.store(true, Ordering::Relaxed);
            *stopped_err.lock() = Some(e);
            return true;
        }
        false
    };
    let live_base = retained.saturating_add(meter.mark());
    let live = AtomicUsize::new(live_base);
    let local_peak = AtomicUsize::new(session.peak.get());
    let charge_lock = parking_lot::Mutex::new(session.admitted.load(Ordering::Relaxed));
    let max_mem = limits.max_memory;
    let charge_fn = limits
        .charge
        .as_deref()
        .map(|c| c as &(dyn Fn(usize) -> bool + Sync));
    let budget = |delta: isize| -> Result<(), usize> {
        if delta == 0 {
            return Ok(());
        }
        if delta > 0 {
            let add = delta as usize;
            let prev = live.fetch_add(add, Ordering::Relaxed);
            let Some(next) = prev.checked_add(add) else {
                live.fetch_sub(add, Ordering::Relaxed);
                return Err(usize::MAX);
            };
            let mut paid = charge_lock.lock();
            if !cover_memory(next, max_mem, charge_fn, &mut paid) {
                drop(paid);
                live.fetch_sub(add, Ordering::Relaxed);
                return Err(next);
            }
            drop(paid);
            local_peak.fetch_max(next, Ordering::Relaxed);
            Ok(())
        } else {
            let sub = delta.unsigned_abs();
            let _ = live.try_update(Ordering::Relaxed, Ordering::Relaxed, |cur| {
                Some(cur.saturating_sub(sub))
            });
            Ok(())
        }
    };
    let result = f(&stop, &budget);
    session
        .admitted
        .fetch_max(*charge_lock.lock(), Ordering::Relaxed);
    session
        .peak
        .set(session.peak.get().max(local_peak.load(Ordering::Relaxed)));
    match result {
        Ok(val) => Ok(Some(val)),
        Err(taxonomy::Halt::Stopped) => {
            if let Some(e) = stopped_err.into_inner() {
                Err(e)
            } else {
                Err(Error::Cancelled)
            }
        }
        Err(taxonomy::Halt::Memory(_)) => Ok(None),
    }
}

/// Entry point called from `Saturation::run_with_all` before expensive fallback attempts.
pub(super) fn classify(
    sat: &mut Saturation,
    rows: &[&K],
    changes: Option<Changes<'_>>,
    session: &Session<'_>,
) -> Result<Option<(bool, Taxonomy, Stats)>, Error> {
    let limits = session.limits;
    if rows.is_empty() {
        return Ok(None);
    }
    let retained = sat.pre_plan_live_bytes_poll(session.held, limits)?;
    let accept = |n: usize| {
        retained
            .checked_add(n)
            .is_some_and(|total| session.accept(total))
    };
    let meter = Meter::new(Some(&accept));
    let out = classify_with_meter(
        sat,
        rows,
        changes,
        session,
        retained,
        &meter,
        #[cfg(test)]
        None,
    );
    debug_assert_eq!(
        meter.mark(),
        0,
        "definition_projection leaked meter reservation"
    );
    out
}

fn classify_with_meter(
    sat: &mut Saturation,
    rows: &[&K],
    changes: Option<Changes<'_>>,
    session: &Session<'_>,
    retained: usize,
    meter: &Meter<'_>,
    #[cfg(test)] force_joint: Option<&std::cell::Cell<bool>>,
) -> Result<Option<(bool, Taxonomy, Stats)>, Error> {
    let limits = session.limits;
    let start = Instant::now();
    let _classify_scope = MeterScope::new(meter);

    let Some(plan) = build_plan(rows, meter, limits)? else {
        return Ok(None);
    };
    let planning_elapsed = start.elapsed();

    // Reuse the class IDs assigned by the planner.
    let n_classes = plan.all_classes.len();
    let n_inds = plan.all_individuals.len();
    let class_id = plan.class_id;
    let class_id_bytes = plan.class_id_bytes;
    let (mut ind_id, _ind_id_bytes): (FxHashMap<&str, u32>, usize) =
        hash_map_with_cap_admitted(meter, n_inds, limits)?;
    for (i, ind) in plan.all_individuals.iter().enumerate() {
        ind_id.insert(ind.as_str(), i as u32);
    }

    let mut agg = AggStats::default();

    // Build deduplicated TargetDag and SourceDag bottom-up over `plan.projected`,
    // pre-admitting every flattened operand list, cloned key, and intern-map rehash.
    let mut target_dag = TargetDag::new(meter, limits)?;
    let mut source_dag = SourceDag::new(meter, limits)?;
    let mut dag_ops = 0usize;
    for (i, def) in plan.projected.iter().enumerate() {
        if i.is_multiple_of(POLL_STEP) {
            poll(limits)?;
        }
        let tid = target_dag.lower_expr(
            def.body,
            &class_id,
            &plan.proj_pos,
            &mut dag_ops,
            meter,
            limits,
        )?;
        admit(meter.push(&mut target_dag.proj_target, tid), limits)?;
        let sid = source_dag.lower_expr(
            def.body,
            &class_id,
            &plan.proj_pos,
            &mut dag_ops,
            meter,
            limits,
        )?;
        admit(meter.push(&mut source_dag.proj_source, sid), limits)?;
    }
    target_dag.finish_intern(meter);
    source_dag.finish_intern(meter);

    // Collect required target proxy IDs and required source proxy IDs.
    let mut target_proxies: Vec<u32> = Vec::new();
    for (i, &need) in target_dag.needs_proxy.iter().enumerate() {
        if need {
            admit(meter.push(&mut target_proxies, i as u32), limits)?;
        }
    }
    let mut source_proxies: Vec<u32> = Vec::new();
    for (i, &need) in source_dag.needs_proxy.iter().enumerate() {
        if need {
            admit(meter.push(&mut source_proxies, i as u32), limits)?;
        }
    }

    // L entails its expression, which entails R. Every model of the
    // retained core extends by giving each proxy exactly its expression.
    // Thus the four requested relations in this one bound are exact.
    // Keep the ordinary component planner on a declined or over-budget run.
    let large_core = plan.core_rows.len() >= 100_000;
    #[cfg(test)]
    let large_core = large_core || force_joint.is_some();
    let joint = if !target_proxies.is_empty()
        && !source_proxies.is_empty()
        && (plan.detached.is_some() || plan.all_individuals.is_empty())
        && large_core
        && limits.charge.is_none()
        && limits.cancelled.is_none()
        && limits.deadline.is_none()
        && limits.dl_work.is_none()
        && limits.dl_attempt_work.is_none()
        && limits.dl_attempt_width.is_none()
        && bounds::enabled(limits)
    {
        let scope = MeterScope::new(meter);
        let attempt = || -> Result<_, Error> {
            let mut extra = Vec::new();
            if !emit_target_axioms(
                &target_dag,
                &target_proxies,
                &plan.all_classes,
                &mut extra,
                meter,
                limits,
            )? || !emit_source_axioms(
                &source_dag,
                &source_proxies,
                &plan.all_classes,
                &mut extra,
                meter,
                limits,
            )? {
                return Ok(ComponentOutcome::Memory);
            }
            let mut base = vec_with_cap_admitted(
                meter,
                plan.core_rows.len() + plan.extra_core_decls.len(),
                limits,
            )?;
            base.extend_from_slice(&plan.core_rows);
            base.extend(plan.extra_core_decls.iter());
            run_component(
                Some((Probes::Joint, None)),
                &base,
                &extra,
                session,
                meter,
                retained,
            )
        };
        match attempt() {
            Ok(ComponentOutcome::Complete(comp))
                if comp.sat.index.is_some() || comp.sat.split_answer.is_some() =>
            {
                scope.settle(0, comp.guard.bytes());
                Some(comp)
            }
            Ok(_) | Err(Error::Memory { .. }) => None,
            Err(e) => return Err(e),
        }
    } else {
        None
    };
    let joined = joint.is_some();
    #[cfg(test)]
    if let Some(used) = force_joint {
        used.set(joined);
    }
    // Step 3a: Classify the core ontology (including synthetic declarations for any
    // non-projected class that occurred only in removed projected or detached axioms).
    let LiveComponent {
        sat: mut core_sat,
        consistent: core_consistent,
        tax: core_tax,
        stats: core_stats,
        guard: mut core_guard,
    } = if let Some(comp) = joint {
        comp
    } else {
        match run_component(
            None,
            &plan.core_rows,
            &plan.extra_core_decls,
            session,
            meter,
            retained,
        )? {
            ComponentOutcome::Complete(comp) => comp,
            ComponentOutcome::Memory | ComponentOutcome::Declined => return Ok(None),
        }
    };
    agg.absorb(&core_stats);
    let role_hierarchy = RoleHierarchySnapshot::capture(
        &core_sat,
        &plan.all_object_properties,
        &plan.all_data_properties,
        meter,
        limits,
    )?;

    // If the core is inconsistent, the whole ontology is inconsistent.
    if !core_consistent {
        saturate::retire_contexts(&mut core_sat, limits);
        drop((core_sat, core_tax, core_guard));
        let Some((tax, _tax_bytes)) =
            build_taxonomy_with_session(session, retained, meter, |stop, budget| {
                taxonomy::build_inconsistent(&plan.all_classes, limits.threads, stop, budget)
            })?
        else {
            return Ok(None);
        };
        let individuals = match plan.detached {
            Some(det) => det.subjects,
            None => plan.all_individuals,
        };
        let split_answer = Box::new(SplitAnswer {
            consistent: false,
            taxonomy: tax.clone(),
            individuals,
            node_insts: Vec::new(),
            role_hierarchy: Some(role_hierarchy),
        });
        let split_bytes = split_answer.owned_bytes();
        let outside = session.outside(rows, meter.mark().saturating_add(split_bytes))?;
        let publish_need = retained
            .saturating_add(meter.mark())
            .saturating_add(split_bytes)
            .max(
                session
                    .held
                    .saturating_add(split_bytes)
                    .saturating_add(Interner::EMPTY_INIT_BYTES),
            );
        if !session.accept(publish_need) {
            return Ok(None);
        }
        sat.reset_empty();
        sat.consistent = false;
        sat.dirty = false;
        sat.projected = true;
        sat.excluded.clear();
        sat.partial = None;
        sat.split_answer = Some(split_answer);
        let final_memory = sat.retained_bytes(session.held, 0, 0);
        let _ = session.accept(final_memory);
        let stats = finish_stats(
            agg,
            planning_elapsed,
            Duration::ZERO,
            outside,
            final_memory,
            tax.estimated_bytes(),
            session.peak.get(),
            limits.threads,
            changes,
            rows.len(),
        );
        return Ok(Some((false, tax, stats)));
    }

    // Fast path: detached ABox ONLY (zero projected definitions).
    if plan.projected.is_empty() {
        let det = plan
            .detached
            .expect("plan has either projected defs or detached assertions");
        saturate::retire_contexts(&mut core_sat, limits);
        drop(core_sat);
        core_guard.shrink(core_tax.estimated_bytes());
        let split_answer = Box::new(SplitAnswer {
            consistent: true,
            taxonomy: core_tax.clone(),
            individuals: det.subjects,
            node_insts: Vec::new(),
            role_hierarchy: Some(role_hierarchy),
        });
        let split_bytes = split_answer.owned_bytes();
        let outside = session.outside(rows, meter.mark().saturating_add(split_bytes))?;
        let publish_need = retained
            .saturating_add(meter.mark())
            .saturating_add(split_bytes)
            .max(
                session
                    .held
                    .saturating_add(split_bytes)
                    .saturating_add(Interner::EMPTY_INIT_BYTES),
            );
        if !session.accept(publish_need) {
            return Ok(None);
        }
        sat.reset_empty();
        sat.consistent = true;
        sat.dirty = false;
        sat.projected = true;
        sat.excluded.clear();
        sat.partial = None;
        sat.split_answer = Some(split_answer);
        let final_memory = sat.retained_bytes(session.held, 0, 0);
        let _ = session.accept(final_memory);
        let stats = finish_stats(
            agg,
            planning_elapsed,
            Duration::ZERO,
            outside,
            final_memory,
            core_tax.estimated_bytes(),
            session.peak.get(),
            limits.threads,
            changes,
            rows.len(),
        );
        return Ok(Some((true, core_tax, stats)));
    }

    // Extract core class hierarchy and (if any) retained core individual types.
    let mut core_unsat = vec_filled_admitted(meter, n_classes, false, limits)?;
    let mut core_is_top = vec_filled_admitted(meter, n_classes, false, limits)?;
    let mut core_class_sub_col: Vec<Vec<u32>> =
        vec_filled_admitted(meter, n_classes, Vec::new(), limits)?;
    let mut core_class_ind_col: Vec<Vec<u32>> =
        vec_filled_admitted(meter, n_classes, Vec::new(), limits)?;
    let track_inds = plan.detached.is_none() && !plan.all_individuals.is_empty();

    for c in &core_tax.top().classes {
        if let Some(&cid) = class_id.get(c.as_str()) {
            core_is_top[cid as usize] = true;
        }
    }
    for c in &core_tax.bottom().classes {
        if let Some(&cid) = class_id.get(c.as_str()) {
            core_unsat[cid as usize] = true;
        }
    }
    let mut dense = reconstruct::dense(&core_tax, &class_id, true, meter, limits)?;
    for (node_idx, node) in core_tax.nodes().iter().enumerate() {
        if node_idx == taxonomy::TOP_NODE || node_idx == taxonomy::BOTTOM_NODE {
            continue;
        }
        if node_idx.is_multiple_of(POLL_STEP) {
            poll(limits)?;
        }
        if !track_inds
            && let Some((cid, col)) = dense.as_mut().and_then(|index| index.take_single(node_idx))
        {
            core_class_sub_col[cid] = col;
            continue;
        }
        let mut sub_cids = TrackedU32Vec::new(meter);
        let subclasses = if let Some(index) = &dense {
            index.column(node_idx)
        } else {
            for c in &node.classes {
                if let Some(&cid) = class_id.get(c.as_str()) {
                    sub_cids.push(cid, limits)?;
                }
            }
            let Some(descs) = walk_descendants_checked(&core_tax, node_idx, meter, limits)? else {
                return Ok(None);
            };
            let descs_bytes = vec_bytes(&descs);
            let mut desc_err: Option<Error> = None;
            'core_desc: for (di, &desc) in descs.iter().enumerate() {
                if di.is_multiple_of(POLL_STEP)
                    && let Err(e) = poll(limits)
                {
                    desc_err = Some(e);
                    break;
                }
                for c in &core_tax.node(desc).classes {
                    if let Some(&cid) = class_id.get(c.as_str())
                        && let Err(e) = sub_cids.push(cid, limits)
                    {
                        desc_err = Some(e);
                        break 'core_desc;
                    }
                }
            }
            drop(descs);
            meter.free(descs_bytes);
            if let Some(e) = desc_err {
                return Err(e);
            }
            sub_cids.sort_dedup();
            &sub_cids.vec
        };
        let mut node_inds = TrackedU32Vec::new(meter);
        if track_inds && let Some(d) = node.classes.first().and_then(|c| core_sat.describe(c)) {
            for ind in &d.instances {
                if let Some(&iid) = ind_id.get(ind.as_str()) {
                    node_inds.push(iid, limits)?;
                }
            }
            node_inds.sort_dedup();
        }
        let mut store = |cid: u32| -> Result<(), Error> {
            extend_slice_admitted(
                meter,
                &mut core_class_sub_col[cid as usize],
                subclasses,
                limits,
            )?;
            if track_inds {
                extend_slice_admitted(
                    meter,
                    &mut core_class_ind_col[cid as usize],
                    &node_inds.vec,
                    limits,
                )?;
            }
            Ok(())
        };
        if let Some(index) = &dense {
            for &cid in index.classes(node_idx) {
                store(cid)?;
            }
        } else {
            for c in &node.classes {
                if let Some(&cid) = class_id.get(c.as_str()) {
                    store(cid)?;
                }
            }
        }
    }
    // The probe batches can use the proved common superclasses of
    // disjuncts immediately. Keep only that taxonomy, never its contexts.
    if !joined {
        drop(dense.take());
    }
    saturate::retire_contexts(&mut core_sat, limits);
    drop(core_sat);
    if joined || agg.bounds_certified {
        core_guard.shrink(core_tax.estimated_bytes());
        agg.core = Some(core_tax);
    } else {
        drop(core_tax);
        core_guard.shrink(0);
    }

    // Step 4a: Core -> Target probes (batched, partitioning only on memory refusal).
    let n_targets = target_dag.nodes.len();
    let mut target_is_top = vec_filled_admitted(meter, n_targets, false, limits)?;
    let mut target_core_cols: Vec<Vec<u32>> =
        vec_filled_admitted(meter, n_targets, Vec::new(), limits)?;
    let mut target_ind_cols: Vec<Vec<u32>> =
        vec_filled_admitted(meter, n_targets, Vec::new(), limits)?;
    if joined {
        let tax = agg.core.as_ref().unwrap();
        for &t in &target_proxies {
            poll(limits)?;
            let tmp = MeterGuard::admit(meter, TargetDag::proxy_class_len(t).saturating_mul(2))
                .ok_or_else(|| mem_err(limits))?;
            let Some(node) = tax.node_of(&TargetDag::proxy_class(t)) else {
                return Ok(None);
            };
            drop(tmp);
            if node == taxonomy::TOP_NODE {
                target_is_top[t as usize] = true;
            } else if node != taxonomy::BOTTOM_NODE {
                if let Some(index) = &dense {
                    extend_slice_admitted(
                        meter,
                        &mut target_core_cols[t as usize],
                        index.column(node),
                        limits,
                    )?;
                    continue;
                }
                let Some(descs) = walk_descendants_checked(tax, node, meter, limits)? else {
                    return Ok(None);
                };
                let bytes = vec_bytes(&descs);
                for &x in std::iter::once(&node).chain(&descs) {
                    for c in &tax.node(x).classes {
                        if let Some(&id) = class_id.get(c.as_str()) {
                            admit(meter.push(&mut target_core_cols[t as usize], id), limits)?;
                        }
                    }
                }
                drop(descs);
                meter.free(bytes);
            }
        }
    } else if !target_proxies.is_empty() {
        let ok = run_target_batches(
            &plan.core_rows,
            &target_dag,
            &target_proxies,
            &plan.all_classes,
            &class_id,
            &ind_id,
            track_inds,
            &mut target_is_top,
            &mut target_core_cols,
            &mut target_ind_cols,
            &mut agg,
            session,
            meter,
            retained,
        )?;
        if !ok {
            return Ok(None);
        }
    }

    // Step 4b: Source blocks -> (Core ∪ Surviving Simplified Targets) over bottom-locality modules.
    let n_sources = source_dag.nodes.len();
    let mut source_unsat = vec_filled_admitted(meter, n_sources, false, limits)?;
    let mut source_core_subs: Vec<Vec<u32>> =
        vec_filled_admitted(meter, n_sources, Vec::new(), limits)?;
    let mut source_target_hits: Vec<Vec<u32>> =
        vec_filled_admitted(meter, n_sources, Vec::new(), limits)?;
    if joined {
        let tax = agg.core.as_ref().unwrap();
        for &id in &source_proxies {
            poll(limits)?;
            let tmp = MeterGuard::admit(meter, SourceDag::proxy_class_len(id).saturating_mul(2))
                .ok_or_else(|| mem_err(limits))?;
            let Some(node) = tax.node_of(&SourceDag::proxy_class(id)) else {
                return Ok(None);
            };
            drop(tmp);
            let i = id as usize;
            if node == taxonomy::BOTTOM_NODE {
                source_unsat[i] = true;
                continue;
            }
            let Some(ancs) = walk_ancestors_checked(tax, node, meter, limits)? else {
                return Ok(None);
            };
            let bytes = vec_bytes(&ancs);
            for &x in std::iter::once(&node)
                .chain(&ancs)
                .chain(std::iter::once(&taxonomy::TOP_NODE))
            {
                if let Some(index) = &dense {
                    extend_slice_admitted(
                        meter,
                        &mut source_core_subs[i],
                        index.classes(x),
                        limits,
                    )?;
                    extend_slice_admitted(
                        meter,
                        &mut source_target_hits[i],
                        index.targets(x),
                        limits,
                    )?;
                    continue;
                }
                for c in &tax.node(x).classes {
                    if let Some(&cid) = class_id.get(c.as_str()) {
                        admit(meter.push(&mut source_core_subs[i], cid), limits)?;
                    } else if let Some(t) = proxy_id(c, "R:") {
                        admit(meter.push(&mut source_target_hits[i], t), limits)?;
                    }
                }
            }
            drop(ancs);
            meter.free(bytes);
        }
    } else if !source_proxies.is_empty() {
        let ok = run_source_block(
            &plan.core_rows,
            &source_dag,
            &target_dag,
            &source_proxies,
            &plan.all_classes,
            &class_id,
            &core_is_top,
            &mut source_unsat,
            &mut source_core_subs,
            &mut source_target_hits,
            &mut agg,
            session,
            meter,
            retained,
        )?;
        if !ok {
            return Ok(None);
        }
    }

    drop((dense, agg.core.take(), core_guard));

    // Step 4c + Step 5: Assemble exact columns, intersect target intersections, scatter rows,
    // intersect source unions, and build the single final taxonomy over the original signature.
    let assembly_start = Instant::now();

    // Assign unified non-union source slot IDs:
    // - `0..n_classes`: original classes (core classes and non-union projected classes)
    // - `n_classes..n_classes + extra_source_proxies.len()`: inline source proxies referenced as
    //   operands of top-level source unions (when not identical to any named class).
    let mut source_proxy_slot: Vec<Vec<u32>> =
        vec_filled_admitted(meter, n_sources, Vec::new(), limits)?;
    let mut core_mirror_slots: Vec<Vec<u32>> =
        vec_filled_admitted(meter, n_classes, Vec::new(), limits)?;
    let mut top_mirror_slots: Vec<u32> = Vec::new();
    let mut extra_source_proxy_id: Vec<u32> = Vec::new();
    let mut source_proxy_anon_slot: Vec<Option<u32>> =
        vec_filled_admitted(meter, n_sources, None, limits)?;
    let mut subs: Vec<(bool, Vec<u32>)> =
        vec_filled_admitted(meter, n_classes, (false, Vec::new()), limits)?;

    // Core classes mark their own unsat status.
    for cid in 0..n_classes {
        if plan.proj_pos[cid].is_none() {
            subs[cid].0 = core_unsat[cid];
        }
    }

    // Register every non-union projected class in its source slot.
    let mut top_level_union_defs: Vec<usize> = Vec::new();
    for (pos, def) in plan.projected.iter().enumerate() {
        if pos.is_multiple_of(POLL_STEP) {
            poll(limits)?;
        }
        let cid = def.class_idx;
        let sid = source_dag.proj_source[pos];
        match &source_dag.nodes[sid as usize] {
            SourceKey::Bottom => {
                subs[cid as usize].0 = true;
            }
            SourceKey::Top => {
                admit(meter.push(&mut top_mirror_slots, cid), limits)?;
            }
            SourceKey::CoreClass(core_cid) => {
                if core_unsat[*core_cid as usize] {
                    subs[cid as usize].0 = true;
                } else {
                    admit(
                        meter.push(&mut core_mirror_slots[*core_cid as usize], cid),
                        limits,
                    )?;
                }
            }
            SourceKey::Union(_) if !source_dag.needs_proxy[sid as usize] => {
                admit(meter.push(&mut top_level_union_defs, pos), limits)?;
            }
            _ => {
                // Backed by source proxy `L_sid`.
                if source_unsat[sid as usize] {
                    subs[cid as usize].0 = true;
                } else {
                    admit(
                        meter.push(&mut source_proxy_slot[sid as usize], cid),
                        limits,
                    )?;
                }
            }
        }
    }

    // Any operand of a top-level source union that is an inline proxy (not directly a named
    // class) needs its own temporary slot so we can collect its full superclass row.
    for (ui, &pos) in top_level_union_defs.iter().enumerate() {
        if ui.is_multiple_of(POLL_STEP) {
            poll(limits)?;
        }
        let sid = source_dag.proj_source[pos];
        if let SourceKey::Union(kids) = &source_dag.nodes[sid as usize] {
            for &ch in kids {
                if source_dag.needs_proxy[ch as usize]
                    && !source_unsat[ch as usize]
                    && source_proxy_slot[ch as usize].is_empty()
                    && source_proxy_anon_slot[ch as usize].is_none()
                {
                    let slot = (n_classes + extra_source_proxy_id.len()) as u32;
                    admit(meter.push(&mut extra_source_proxy_id, ch), limits)?;
                    source_proxy_anon_slot[ch as usize] = Some(slot);
                    admit(
                        meter.push(&mut source_proxy_slot[ch as usize], slot),
                        limits,
                    )?;
                }
            }
        }
    }

    let mut extra_subs: Vec<Vec<u32>> =
        vec_filled_admitted(meter, extra_source_proxy_id.len(), Vec::new(), limits)?;

    // Build full inverted columns for every core class (combining core subclasses, mirrored
    // projected classes, and satisfiable source proxies that reached that core class).
    let core_full_col = if let Some(cols) = reconstruct::columns(
        &core_class_sub_col,
        &core_mirror_slots,
        &source_core_subs,
        &source_proxy_slot,
        &source_unsat,
        |cid| plan.proj_pos[cid].is_some() || core_is_top[cid] || core_unsat[cid],
        meter,
        limits,
    )? {
        cols
    } else {
        let mut core_full_col: Vec<Vec<u32>> =
            vec_filled_admitted(meter, n_classes, Vec::new(), limits)?;
        for cid in 0..n_classes {
            if cid.is_multiple_of(POLL_STEP) {
                poll(limits)?;
            }
            if plan.proj_pos[cid].is_some() || core_is_top[cid] || core_unsat[cid] {
                continue;
            }
            let col = &mut core_full_col[cid];
            for &sub_cid in &core_class_sub_col[cid] {
                admit(meter.push(col, sub_cid), limits)?;
                extend_slice_admitted(meter, col, &core_mirror_slots[sub_cid as usize], limits)?;
            }
        }
        for (sid, reached) in source_core_subs.iter().enumerate() {
            if sid.is_multiple_of(POLL_STEP) {
                poll(limits)?;
            }
            if source_unsat[sid] || source_proxy_slot[sid].is_empty() {
                continue;
            }
            for &cid in reached {
                if !core_is_top[cid as usize] && !core_unsat[cid as usize] {
                    extend_slice_admitted(
                        meter,
                        &mut core_full_col[cid as usize],
                        &source_proxy_slot[sid],
                        limits,
                    )?;
                }
            }
        }
        for col in &mut core_full_col {
            if !col.is_empty() {
                col.sort_unstable();
                col.dedup();
            }
        }

        core_full_col
    };

    // Build full inverted columns for every target proxy (combining core subclasses, mirrored
    // projected classes, and satisfiable source proxies that hit that target proxy).
    let mut target_proxy_full_col = if let Some(cols) = reconstruct::columns(
        &target_core_cols,
        &core_mirror_slots,
        &source_target_hits,
        &source_proxy_slot,
        &source_unsat,
        |t| target_is_top[t],
        meter,
        limits,
    )? {
        cols
    } else {
        let mut target_proxy_full_col: Vec<Vec<u32>> =
            vec_filled_admitted(meter, n_targets, Vec::new(), limits)?;
        for &t in &target_proxies {
            if (t as usize).is_multiple_of(POLL_STEP) {
                poll(limits)?;
            }
            if target_is_top[t as usize] {
                continue;
            }
            let col = &mut target_proxy_full_col[t as usize];
            for &sub_cid in &target_core_cols[t as usize] {
                admit(meter.push(col, sub_cid), limits)?;
                extend_slice_admitted(meter, col, &core_mirror_slots[sub_cid as usize], limits)?;
            }
        }
        for (sid, hits) in source_target_hits.iter().enumerate() {
            if sid.is_multiple_of(POLL_STEP) {
                poll(limits)?;
            }
            if source_unsat[sid] || source_proxy_slot[sid].is_empty() {
                continue;
            }
            for &t in hits {
                if !target_is_top[t as usize] {
                    extend_slice_admitted(
                        meter,
                        &mut target_proxy_full_col[t as usize],
                        &source_proxy_slot[sid],
                        limits,
                    )?;
                }
            }
        }
        for col in &mut target_proxy_full_col {
            if !col.is_empty() {
                col.sort_unstable();
                col.dedup();
            }
        }

        target_proxy_full_col
    };

    // Evaluate all `TargetDag` nodes bottom-up: `(is_top, col)` (plus `ind_col` if tracking inds).
    let mut resolved_top = vec_filled_admitted(meter, n_targets, false, limits)?;
    let mut resolved_col: Vec<Vec<u32>> =
        vec_filled_admitted(meter, n_targets, Vec::new(), limits)?;
    let mut resolved_ind_col: Vec<Vec<u32>> = if track_inds {
        vec_filled_admitted(meter, n_targets, Vec::new(), limits)?
    } else {
        Vec::new()
    };

    let mut level = reconstruct::targets(
        &target_dag,
        (&core_is_top, &core_full_col),
        (&target_is_top, &target_proxy_full_col),
        meter,
        limits,
    );
    let mut instances = if track_inds && level.is_some() {
        reconstruct::targets(
            &target_dag,
            (&core_is_top, &core_class_ind_col),
            (&target_is_top, &target_ind_cols),
            meter,
            limits,
        )
    } else {
        None
    };
    if track_inds
        && instances.is_none()
        && let Some(unused) = level.take()
    {
        let bytes = unused.rows.iter().map(|(_, row)| vec_bytes(row)).sum();
        drop(unused);
        meter.free(bytes);
    }
    for (t, key) in target_dag.nodes.iter().enumerate() {
        if t.is_multiple_of(POLL_STEP) {
            poll(limits)?;
        }
        match key {
            TargetKey::Top => {
                resolved_top[t] = true;
            }
            TargetKey::Bottom => {}
            TargetKey::CoreClass(cid) => {
                resolved_top[t] = core_is_top[*cid as usize];
                if !resolved_top[t] {
                    extend_slice_admitted(
                        meter,
                        &mut resolved_col[t],
                        &core_full_col[*cid as usize],
                        limits,
                    )?;
                    if track_inds {
                        extend_slice_admitted(
                            meter,
                            &mut resolved_ind_col[t],
                            &core_class_ind_col[*cid as usize],
                            limits,
                        )?;
                    }
                }
            }
            TargetKey::Exist(..) | TargetKey::Union(_) => {
                resolved_top[t] = target_is_top[t];
                if !resolved_top[t] {
                    resolved_col[t] = std::mem::take(&mut target_proxy_full_col[t]);
                    if track_inds {
                        resolved_ind_col[t] = std::mem::take(&mut target_ind_cols[t]);
                    }
                }
            }
            TargetKey::Inter(kids) => {
                if let Some(output) = &mut level {
                    (resolved_top[t], resolved_col[t]) = std::mem::take(&mut output.rows[t]);
                    if let Some(instances) = &mut instances {
                        resolved_ind_col[t] = std::mem::take(&mut instances.rows[t].1);
                    }
                    continue;
                }
                // Intersect child columns without extra probe runs, starting with the smallest!
                let mut ordered = TrackedU32Vec::new(meter);
                for &k in kids {
                    if !resolved_top[k as usize] {
                        ordered.push(k, limits)?;
                    }
                }
                if ordered.len() == 0 {
                    resolved_top[t] = true;
                } else {
                    ordered.vec.sort_by_key(|&k| resolved_col[k as usize].len());
                    let mut cur: Vec<u32> = Vec::new();
                    extend_slice_admitted(
                        meter,
                        &mut cur,
                        &resolved_col[ordered.vec[0] as usize],
                        limits,
                    )?;
                    for &k in &ordered.vec[1..] {
                        if cur.is_empty() {
                            break;
                        }
                        let old_bytes = vec_bytes(&cur);
                        let next = intersect_sorted_admitted(
                            &cur,
                            &resolved_col[k as usize],
                            meter,
                            limits,
                        )?;
                        drop(cur);
                        meter.free(old_bytes);
                        cur = next;
                    }
                    resolved_col[t] = cur;
                    if track_inds {
                        ordered
                            .vec
                            .sort_by_key(|&k| resolved_ind_col[k as usize].len());
                        let mut icur: Vec<u32> = Vec::new();
                        extend_slice_admitted(
                            meter,
                            &mut icur,
                            &resolved_ind_col[ordered.vec[0] as usize],
                            limits,
                        )?;
                        for &k in &ordered.vec[1..] {
                            if icur.is_empty() {
                                break;
                            }
                            let old_bytes = vec_bytes(&icur);
                            let next = intersect_sorted_admitted(
                                &icur,
                                &resolved_ind_col[k as usize],
                                meter,
                                limits,
                            )?;
                            drop(icur);
                            meter.free(old_bytes);
                            icur = next;
                        }
                        resolved_ind_col[t] = icur;
                    }
                }
            }
        }
    }

    drop((level, instances));
    // Scatter every original class `b`'s column into `subs[slot]` (and `top` when `is_top`).
    let mut top: Vec<u32> = Vec::new();
    let mut class_ind_col: Vec<Vec<u32>> = if track_inds {
        vec_filled_admitted(meter, n_classes, Vec::new(), limits)?
    } else {
        Vec::new()
    };

    for b in 0..n_classes {
        if b.is_multiple_of(POLL_STEP) {
            poll(limits)?;
        }
        let (is_top, col): (bool, &[u32]) = if let Some(pos) = plan.proj_pos[b] {
            let tid = target_dag.proj_target[pos] as usize;
            if track_inds && !resolved_top[tid] {
                extend_slice_admitted(
                    meter,
                    &mut class_ind_col[b],
                    &resolved_ind_col[tid],
                    limits,
                )?;
            }
            (resolved_top[tid], &resolved_col[tid])
        } else {
            if track_inds && !core_is_top[b] {
                class_ind_col[b] = std::mem::take(&mut core_class_ind_col[b]);
            }
            (core_is_top[b], &core_full_col[b])
        };
        if is_top {
            admit(meter.push(&mut top, b as u32), limits)?;
        } else {
            for &slot in col {
                let s_idx = slot as usize;
                if s_idx < n_classes {
                    if !subs[s_idx].0 {
                        admit(meter.push(&mut subs[s_idx].1, b as u32), limits)?;
                    }
                } else {
                    admit(
                        meter.push(&mut extra_subs[s_idx - n_classes], b as u32),
                        limits,
                    )?;
                }
            }
        }
    }

    // Sort `top`, non-union `subs`, and `extra_subs` before intersecting source unions.
    top.sort_unstable();
    top.dedup();
    // Every `SourceKey::Top` mirrored class has the exact `top` superclass row.
    for &cid in &top_mirror_slots {
        extend_slice_admitted(meter, &mut subs[cid as usize].1, &top, limits)?;
    }
    for (i, (unsat, row)) in subs.iter_mut().enumerate() {
        if i.is_multiple_of(POLL_STEP) {
            poll(limits)?;
        }
        if *unsat {
            let old = vec_bytes(row);
            *row = Vec::new();
            meter.free(old);
        } else {
            row.sort_unstable();
            row.dedup();
        }
    }
    for row in &mut extra_subs {
        row.sort_unstable();
        row.dedup();
    }

    if let Some(output) = reconstruct::unions(
        &source_dag,
        &top_level_union_defs,
        &source_unsat,
        &source_proxy_slot,
        &subs,
        &extra_subs,
        meter,
        limits,
    ) {
        for (&pos, row) in top_level_union_defs.iter().zip(output.rows) {
            let dest = &mut subs[plan.projected[pos].class_idx as usize];
            let bytes = vec_bytes(&dest.1);
            *dest = row;
            meter.free(bytes);
        }
    } else {
        // Map every named class `cid` to its source node's row for source-union intersection.
        // Note: `top_level_union_defs` is already in bottom-up topological order!
        let (mut union_source_class, _usc_bytes): (FxHashMap<u32, u32>, usize) =
            hash_map_with_cap_admitted(meter, top_level_union_defs.len(), limits)?;
        for &pos in &top_level_union_defs {
            let cid = plan.projected[pos].class_idx;
            let sid = source_dag.proj_source[pos];
            union_source_class.entry(sid).or_insert(cid);
        }
        let mut sat_slots: Vec<usize> = Vec::new();
        for (i, &pos) in top_level_union_defs.iter().enumerate() {
            if i.is_multiple_of(POLL_STEP) {
                poll(limits)?;
            }
            let cid = plan.projected[pos].class_idx;
            let sid = source_dag.proj_source[pos];
            let SourceKey::Union(kids) = &source_dag.nodes[sid as usize] else {
                unreachable!();
            };
            sat_slots.clear();
            let mut any_top = false;
            for &ch in kids {
                match &source_dag.nodes[ch as usize] {
                    SourceKey::Bottom => {}
                    SourceKey::Top => {
                        any_top = true;
                    }
                    SourceKey::CoreClass(core_cid) => {
                        let s = *core_cid as usize;
                        if !subs[s].0 {
                            admit(meter.push(&mut sat_slots, s), limits)?;
                        }
                    }
                    SourceKey::Union(_) if !source_dag.needs_proxy[ch as usize] => {
                        if let Some(&rep_cid) = union_source_class.get(&ch) {
                            let s = rep_cid as usize;
                            if !subs[s].0 {
                                admit(meter.push(&mut sat_slots, s), limits)?;
                            }
                        }
                    }
                    _ => {
                        if !source_unsat[ch as usize] {
                            let slot = source_proxy_slot[ch as usize][0] as usize;
                            if slot < n_classes {
                                if !subs[slot].0 {
                                    admit(meter.push(&mut sat_slots, slot), limits)?;
                                }
                            } else {
                                admit(meter.push(&mut sat_slots, slot), limits)?;
                            }
                        }
                    }
                }
            }
            if any_top {
                let mut row = Vec::new();
                extend_slice_admitted(meter, &mut row, &top, limits)?;
                let old_bytes = vec_bytes(&subs[cid as usize].1);
                subs[cid as usize] = (false, row);
                meter.free(old_bytes);
            } else if sat_slots.is_empty() {
                let old_bytes = vec_bytes(&subs[cid as usize].1);
                subs[cid as usize] = (true, Vec::new());
                meter.free(old_bytes);
            } else {
                let slot_slice = |slot: usize| -> &[u32] {
                    if slot < n_classes {
                        subs[slot].1.as_slice()
                    } else {
                        extra_subs[slot - n_classes].as_slice()
                    }
                };
                sat_slots.sort_by_key(|&slot| slot_slice(slot).len());
                let mut cur: Vec<u32> = Vec::new();
                extend_slice_admitted(meter, &mut cur, slot_slice(sat_slots[0]), limits)?;
                for &slot in &sat_slots[1..] {
                    if cur.is_empty() {
                        break;
                    }
                    let old_bytes = vec_bytes(&cur);
                    let next = intersect_sorted_admitted(&cur, slot_slice(slot), meter, limits)?;
                    drop(cur);
                    meter.free(old_bytes);
                    cur = next;
                }
                let old_bytes = vec_bytes(&subs[cid as usize].1);
                subs[cid as usize] = (false, cur);
                meter.free(old_bytes);
            }
        }
    }

    // Drop all intermediate DAG and column buffers before Step 5 and settle `meter` to the
    // exact surviving bytes so row closure and taxonomy build share a tight, accurate ledger.
    let _ = (target_dag.owned_bytes(), source_dag.owned_bytes());
    drop((
        top_level_union_defs,
        core_full_col,
        target_proxy_full_col,
        resolved_col,
        resolved_ind_col,
        resolved_top,
        target_core_cols,
        target_ind_cols,
        target_is_top,
        source_core_subs,
        source_target_hits,
        source_unsat,
        source_proxy_slot,
        core_mirror_slots,
        top_mirror_slots,
        extra_source_proxy_id,
        source_proxy_anon_slot,
        core_unsat,
        core_is_top,
        core_class_sub_col,
        core_class_ind_col,
        target_proxies,
        source_proxies,
        target_dag,
        source_dag,
        extra_subs,
        ind_id,
    ));

    let plan_kept_bytes = vec_bytes(&plan.all_classes)
        .saturating_add(
            plan.all_classes
                .iter()
                .map(|c| c.as_str().len())
                .sum::<usize>(),
        )
        .saturating_add(vec_bytes(&plan.all_individuals))
        .saturating_add(
            plan.all_individuals
                .iter()
                .map(|n| n.as_str().len())
                .sum::<usize>(),
        )
        .saturating_add(vec_bytes(&plan.all_object_properties))
        .saturating_add(
            plan.all_object_properties
                .iter()
                .map(|p| p.as_str().len())
                .sum::<usize>(),
        )
        .saturating_add(vec_bytes(&plan.all_data_properties))
        .saturating_add(
            plan.all_data_properties
                .iter()
                .map(|p| p.as_str().len())
                .sum::<usize>(),
        )
        .saturating_add(vec_bytes(&plan.projected))
        .saturating_add(vec_bytes(&plan.proj_pos))
        .saturating_add(vec_bytes(&plan.core_rows))
        .saturating_add(vec_bytes(&plan.extra_core_decls))
        .saturating_add(
            plan.extra_core_decls
                .iter()
                .map(axiom_retained_heap_bytes)
                .sum::<usize>(),
        )
        .saturating_add(plan.detached.as_ref().map_or(0, |d| {
            vec_bytes(&d.subjects)
                .saturating_add(d.subjects.iter().map(|n| n.as_str().len()).sum::<usize>())
                .saturating_add(vec_bytes(&d.fillers))
                .saturating_add(d.fillers.iter().map(|c| c.as_str().len()).sum::<usize>())
        }));
    let subs_bytes =
        vec_bytes(&subs).saturating_add(subs.iter().map(|(_, r)| vec_bytes(r)).sum::<usize>());
    let top_bytes = vec_bytes(&top);
    let class_ind_col_bytes = vec_bytes(&class_ind_col)
        .saturating_add(class_ind_col.iter().map(vec_bytes).sum::<usize>());
    let step5_live = plan_kept_bytes
        .saturating_add(class_id_bytes)
        .saturating_add(role_hierarchy.owned_bytes())
        .saturating_add(subs_bytes)
        .saturating_add(top_bytes)
        .saturating_add(class_ind_col_bytes);
    meter.settle(0, 0, step5_live);

    // Step 5: Close rows AND build the single final Taxonomy over the original signature under
    // ONE continuous memory ledger so live charges from `close_rows_admitted` (expanded `subs`
    // rows + `closed_top`) carry straight into `build_from_rows` with no reset.
    // A successful sparse close has already charged the replacement rows and
    // closed top on the same meter that seeds the taxonomy budget.
    let closed = reconstruct::close(&mut subs, &top, meter, limits);
    let Some((tax, tax_bytes)) =
        build_taxonomy_with_session(session, retained, meter, |stop, budget| {
            let closed_top = match closed {
                Some(row) => row,
                None => taxonomy::close_rows_admitted(&mut subs, &top, stop, budget)?,
            };
            let built = taxonomy::build_from_rows(
                &plan.all_classes,
                &subs,
                &closed_top,
                limits.threads,
                stop,
                budget,
            );
            let closed_top_bytes = vec_bytes(&closed_top);
            drop(closed_top);
            if closed_top_bytes > 0
                && let Ok(delta) = isize::try_from(closed_top_bytes)
            {
                let _ = budget(-delta);
            }
            built
        })?
    else {
        return Ok(None);
    };
    drop(subs);
    drop(top);
    meter.settle(step5_live, subs_bytes.saturating_add(top_bytes), tax_bytes);

    // Restore individuals and build `SplitAnswer`.
    let (individuals, node_insts) = match plan.detached {
        Some(det) => (det.subjects, Vec::new()),
        None if track_inds => {
            let mut node_insts: Vec<Vec<u32>> =
                vec_filled_admitted(meter, tax.nodes().len(), Vec::new(), limits)?;
            for (node_idx, node) in tax.nodes().iter().enumerate() {
                if node_idx == taxonomy::TOP_NODE || node_idx == taxonomy::BOTTOM_NODE {
                    continue;
                }
                if let Some(first) = node.classes.first()
                    && let Some(&cid) = class_id.get(first.as_str())
                {
                    node_insts[node_idx] = std::mem::take(&mut class_ind_col[cid as usize]);
                }
            }
            (plan.all_individuals, node_insts)
        }
        None => (plan.all_individuals, Vec::new()),
    };

    let split_answer = Box::new(SplitAnswer {
        consistent: true,
        taxonomy: tax.clone(),
        individuals,
        node_insts,
        role_hierarchy: Some(role_hierarchy),
    });
    let split_bytes = split_answer.owned_bytes();
    let outside = session.outside(rows, meter.mark().saturating_add(split_bytes))?;
    let publish_need = retained
        .saturating_add(meter.mark())
        .saturating_add(split_bytes)
        .max(
            session
                .held
                .saturating_add(split_bytes)
                .saturating_add(Interner::EMPTY_INIT_BYTES),
        );
    if !session.accept(publish_need) {
        return Ok(None);
    }
    let assembly_elapsed = assembly_start.elapsed();

    sat.reset_empty();
    sat.consistent = true;
    sat.dirty = false;
    sat.projected = true;
    sat.excluded.clear();
    sat.partial = None;
    sat.split_answer = Some(split_answer);
    let final_memory = sat.retained_bytes(session.held, 0, 0);
    let _ = session.accept(final_memory);

    let stats = finish_stats(
        agg,
        planning_elapsed,
        assembly_elapsed,
        outside,
        final_memory,
        tax.estimated_bytes(),
        session.peak.get(),
        limits.threads,
        changes,
        rows.len(),
    );
    Ok(Some((true, tax, stats)))
}

#[allow(clippy::too_many_arguments)]
fn finish_stats(
    agg: AggStats,
    planning: Duration,
    assembly: Duration,
    outside: OutsideEl,
    retained_bytes: usize,
    taxonomy_bytes: usize,
    peak_memory: usize,
    threads: usize,
    changes: Option<Changes<'_>>,
    row_count: usize,
) -> Stats {
    let mut stats = Stats::default();
    stats.outside_el = outside;
    stats.tier = stats.outside_el.tier();
    stats.threads = threads.max(1);
    stats.added = changes.map_or(row_count, |c| c.added.len());
    stats.removed = changes.map_or(0, |c| c.removed.len());
    stats.index = agg.index + planning;
    stats.saturation = agg.saturation;
    stats.marking = agg.marking;
    stats.taxonomy = agg.taxonomy + assembly;
    stats.conclusions = agg.conclusions;
    stats.conjunctions = agg.conjunctions;
    stats.contexts = agg.contexts;
    stats.dl_work = agg.dl_work;
    stats.dl_contexts = agg.dl_contexts;
    stats.dl_stored = agg.dl_stored;
    stats.clauses = agg.clauses;
    stats.dl_tests = agg.dl_tests;
    stats.dl_tests_held = agg.dl_tests_held;
    stats.dl_testing = agg.dl_testing;
    stats.bounds_runs = agg.bounds_runs;
    stats.bounds_settled = agg.bounds_settled;
    stats.bounds_guarded = agg.bounds_guarded;
    stats.bounds_split = agg.bounds_split;
    stats.bounds_tableau = agg.bounds_tableau;
    stats.bounds_certified = agg.bounds_certified;
    stats.horn_deferred = agg.horn_deferred;
    stats.taxonomy_memory = taxonomy_bytes;
    stats.memory = retained_bytes;
    stats.peak_memory = peak_memory.max(retained_bytes);
    stats
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ofn_read;

    #[test]
    fn projection_polls_across_short_profile_and_shape_scans() {
        let doc = ofn_read::parse(
            "Prefix(:=<urn:test:>) Ontology(
            SubClassOf(:A ObjectAllValuesFrom(:r :B)) Declaration(Class(:A)))",
        )
        .unwrap();
        let limits = Limits {
            cancelled: Some(std::sync::Arc::new(|| true)),
            ..Limits::default()
        };
        // Three EL visits and four shape visits per universal, then one
        // EL visit per declaration. Neither traversal alone reaches 32.
        let mut rows = vec![&doc.axioms[0].kind; 4];
        rows.extend([&doc.axioms[1].kind; 4]);
        assert_eq!(any_disjunctive_polled(&rows[..7], &limits), Ok(false));
        assert_eq!(
            any_disjunctive_polled(&rows, &limits),
            Err(Error::Cancelled)
        );
    }

    #[test]
    fn projection_keeps_sorted_unique_names_with_and_without_detachment() {
        for (assertions, detached) in [
            (
                "ClassAssertion(ObjectSomeValuesFrom(:s :A) :z)
              ClassAssertion(ObjectSomeValuesFrom(:s :A) :a)
              ClassAssertion(ObjectSomeValuesFrom(:s :A) :z)",
                true,
            ),
            (
                "ObjectPropertyAssertion(:s :z :a)
              ObjectPropertyAssertion(:s :a :z)",
                false,
            ),
        ] {
            let doc = ofn_read::parse(&format!(
                "Prefix(:=<urn:test:>) Ontology(
                EquivalentClasses(:D ObjectSomeValuesFrom(:r :A)) {assertions})"
            ))
            .unwrap();
            let rows: Vec<_> = doc.axioms.iter().map(|a| &a.kind).collect();
            let meter = Meter::new(None);
            let plan = build_plan(&rows, &meter, &proj_limits(1)).unwrap().unwrap();
            assert_eq!(plan.detached.is_some(), detached);
            assert_eq!(
                plan.all_individuals
                    .iter()
                    .map(|v| v.as_str())
                    .collect::<Vec<_>>(),
                ["urn:test:a", "urn:test:z"]
            );
            assert_eq!(
                plan.all_object_properties
                    .iter()
                    .map(|v| v.as_str())
                    .collect::<Vec<_>>(),
                ["urn:test:r", "urn:test:s"]
            );
            if let Some(det) = plan.detached {
                assert_eq!(det.subjects, plan.all_individuals);
            }
        }
    }

    #[test]
    fn projection_screen_counts_distinct_declarations_and_only_retained_disjunctions() {
        let doc = ofn_read::parse(
            "Prefix(:=<urn:test:>) Ontology(
            EquivalentClasses(:D ObjectUnionOf(:A :B))
            ClassAssertion(:C :a)
            SubClassOf(:C ObjectUnionOf(:A :B))
            Declaration(Class(:X)))",
        )
        .unwrap();
        let limits = Limits::default();
        let mut rows = vec![&doc.axioms[0].kind; MIN_PROJECTED_DEFS];
        let names: Vec<_> = (0..=8 * MIN_PROJECTED_DEFS)
            .map(|i| K::Declaration(Entity::Class(Class::new(format!("urn:test:{i:05}")))))
            .collect();
        rows.extend(&names);
        rows.push(&doc.axioms[1].kind);
        assert!(!below_projection_threshold(&rows, &limits).unwrap());
        rows.push(&doc.axioms[2].kind);
        assert!(below_projection_threshold(&rows, &limits).unwrap());
        rows.truncate(MIN_PROJECTED_DEFS);
        rows.extend([&doc.axioms[3].kind; 8 * MIN_PROJECTED_DEFS + 1]);
        rows.extend([&doc.axioms[1].kind, &doc.axioms[2].kind]);
        assert!(!below_projection_threshold(&rows, &limits).unwrap());
        assert!(below_projection_threshold(&rows[1..], &limits).unwrap());
        rows.truncate(rows.len() - 2);
        assert!(!below_projection_threshold(&rows[1..], &limits).unwrap());
    }

    #[test]
    fn small_projection_keeps_the_direct_run_when_the_core_is_disjunctive() {
        use std::fmt::Write;
        let mut source = String::from("Prefix(:=<urn:test:>) Ontology(\n");
        for i in 0..MIN_PROJECTED_DEFS {
            writeln!(
                source,
                "EquivalentClasses(:D{i} ObjectSomeValuesFrom(:r :A))"
            )
            .unwrap();
        }
        for i in 0..MIN_PROJECTED_DEFS * 8 {
            writeln!(source, "SubClassOf(:C{i} :A)").unwrap();
        }
        source.push_str("SubClassOf(:A ObjectUnionOf(:B :C)))");
        let doc = ofn_read::parse(&source).unwrap();
        let rows: Vec<_> = doc.axioms.iter().map(|a| &a.kind).collect();
        let meter = Meter::new(None);
        assert!(
            build_plan(&rows, &meter, &Limits::default())
                .unwrap()
                .is_none()
        );
        assert_eq!(meter.mark(), 0);
        let forced = build_plan(&rows, &meter, &proj_limits(1)).unwrap().unwrap();
        assert_eq!(forced.projected.len(), MIN_PROJECTED_DEFS);
    }

    fn proj_limits(threads: usize) -> Limits {
        Limits {
            threads,
            force_projection: true,
            no_projection: false,
            bounds: true,
            ..Limits::default()
        }
    }

    fn base_limits(threads: usize) -> Limits {
        Limits {
            threads,
            force_projection: false,
            no_projection: true,
            bounds: true,
            ..Limits::default()
        }
    }

    fn assert_differential_eq(ofn: &str, expect_projected: bool) -> (Saturation, Classification) {
        let doc = ofn_read::parse(ofn).expect("valid test OFN");
        let rows: Vec<&K> = doc.axioms.iter().map(|a| &a.kind).collect();

        let mut base_sat = Saturation::new();
        let base_out = base_sat
            .classify(&rows, None, &base_limits(1))
            .expect("baseline classify");
        assert!(base_out.complete, "baseline must be complete");

        let mut proj_sat = Saturation::new();
        let proj_out = proj_sat
            .classify(&rows, None, &proj_limits(1))
            .expect("projected classify");
        assert!(proj_out.complete, "projected must be complete");
        // The projection's answer keeps its split answer. A certificate of the Horn
        // bounds marks its saturation projected as well and keeps none.
        assert_eq!(
            proj_sat.projected && proj_sat.split_answer.is_some(),
            expect_projected,
            "unexpected projection activation"
        );
        assert_eq!(
            proj_out.consistent, base_out.consistent,
            "consistency mismatch"
        );
        assert_eq!(proj_out.taxonomy, base_out.taxonomy, "taxonomy mismatch");
        assert_eq!(
            proj_sat.realization(),
            base_sat.realization(),
            "realization mismatch"
        );

        // Verify `visit_realization` matches `realization()`.
        if let Some(real) = proj_sat.realization() {
            let mut visited: BTreeMap<String, Vec<String>> = BTreeMap::new();
            let res = proj_sat
                .visit_realization(&mut |ind, types| {
                    let mut v: Vec<String> = types.map(str::to_owned).collect();
                    v.sort();
                    v.dedup();
                    visited.insert(ind.to_owned(), v);
                    true
                })
                .expect("visit_realization available");
            assert_eq!(res, Some(real.consistent));
            let expected: BTreeMap<String, Vec<String>> = real
                .types
                .iter()
                .map(|(i, cs)| {
                    (
                        i.as_str().to_owned(),
                        cs.iter().map(|c| c.as_str().to_owned()).collect(),
                    )
                })
                .collect();
            assert_eq!(visited, expected, "visit_realization mismatch");
        }

        // Verify `describe` matches for EVERY class in the taxonomy (plus Thing and Nothing).
        for c in base_out
            .taxonomy
            .classes()
            .cloned()
            .chain([Class::thing(), Class::nothing()])
        {
            assert_eq!(
                proj_sat.describe(&c),
                base_sat.describe(&c),
                "describe mismatch for {c:?}"
            );
        }

        // Verify 1T vs 4T cautious/eager determinism on projected path.
        for (threads, expansion) in [
            (1, Expansion::Eager),
            (4, Expansion::Cautious),
            (4, Expansion::Eager),
        ] {
            let mut s = Saturation::new();
            let o = s
                .classify(
                    &rows,
                    None,
                    &Limits {
                        expansion,
                        ..proj_limits(threads)
                    },
                )
                .expect("determinism classify");
            assert_eq!(o.consistent, proj_out.consistent);
            assert_eq!(o.taxonomy, proj_out.taxonomy);
            assert_eq!(s.realization(), proj_sat.realization());
        }

        (proj_sat, proj_out)
    }

    #[test]
    fn joint_and_separate_probes_reconstruct_identical_rows() {
        let body = r#"
            SubClassOf(:P ObjectUnionOf(:Q :R))
            SubClassOf(:Q :S)
            SubClassOf(:R :S)
            EquivalentClasses(:A :Alias)
            SubClassOf(:A :B)
            SubClassOf(:B :C)
            SubClassOf(:C :B)
            SubClassOf(:X ObjectSomeValuesFrom(:r :A))
            SubClassOf(:D owl:Nothing)
            SubClassOf(:E owl:Nothing)
            SubClassOf(owl:Thing :T)
            EquivalentClasses(:TopCopy ObjectUnionOf(:T owl:Thing))
            EquivalentClasses(:Mirror ObjectIntersectionOf(:A owl:Thing))
            EquivalentClasses(:Empty ObjectUnionOf(:D :E))
            EquivalentClasses(:Mix ObjectUnionOf(:A :D))
            EquivalentClasses(:Ex ObjectSomeValuesFrom(:r :Alias))
            EquivalentClasses(:Both ObjectIntersectionOf(:Ex :B))
            EquivalentClasses(:Extra ObjectUnionOf(ObjectSomeValuesFrom(:r :C) :A))
            EquivalentClasses(:Nested ObjectUnionOf(:Mix :Extra))
            EquivalentClasses(:WithTop ObjectIntersectionOf(:A :T))
        "#;
        for assertion in ["", "ClassAssertion(:A :i) ClassAssertion(:X :j)"] {
            let doc = ofn_read::parse(&format!(
                "Prefix(:=<urn:test:>) Prefix(owl:=<http://www.w3.org/2002/07/owl#>) Ontology({body} {assertion})"
            )).unwrap();
            let rows: Vec<_> = doc.axioms.iter().map(|a| &a.kind).collect();
            let mut baseline = Saturation::new();
            let direct = baseline.classify(&rows, None, &base_limits(1)).unwrap();
            let mut expected = None;
            for (threads, joint) in [(1, false), (4, false), (1, true), (4, true)] {
                if joint && !assertion.is_empty() {
                    continue;
                }
                let cap = 2usize << 30;
                let limits = Limits {
                    max_memory: Some(cap),
                    horn_memory: Some(cap),
                    ..proj_limits(threads)
                };
                let session = Session {
                    limits: &limits,
                    admitted: &std::sync::Arc::new(AtomicUsize::new(0)),
                    held: 0,
                    peak: std::cell::Cell::new(0),
                    defer: std::cell::Cell::new(false),
                };
                let mut sat = Saturation::new();
                let retained = sat.pre_plan_live_bytes_poll(0, &limits).unwrap();
                let accept = |n| session.accept(retained + n);
                let meter = Meter::new(Some(&accept));
                let used_joint = std::cell::Cell::new(false);
                let (ok, tax, stats) = classify_with_meter(
                    &mut sat,
                    &rows,
                    None,
                    &session,
                    retained,
                    &meter,
                    joint.then_some(&used_joint),
                )
                .unwrap()
                .expect("projection");
                assert_eq!(used_joint.get(), joint);
                assert_eq!(meter.mark(), 0);
                assert!(stats.peak_memory <= cap);
                assert!(ok && direct.consistent);
                assert_eq!(tax, direct.taxonomy);
                assert_eq!(sat.realization(), baseline.realization());
                let split = sat.split_answer.as_ref().unwrap();
                // Include every equivalence member and both edge directions in
                // node order, as well as the order of every instance column.
                let bytes = format!(
                    "{:?}{:?}{:?}",
                    tax.nodes(),
                    split.individuals,
                    split.node_insts
                )
                .into_bytes();
                assert_eq!(expected.get_or_insert_with(|| bytes.clone()), &bytes);
            }
        }
    }

    #[test]
    fn sparse_target_intersections_match_serial_under_a_tight_cap() {
        const GROUP: usize = 32;
        const WIDTH: usize = 8192;
        // Each pair shares only its last ID, and only for matching parity.
        let cols: Vec<Vec<u32>> = (0..2 * GROUP)
            .map(|i| {
                let side = usize::from(i >= GROUP);
                (0..WIDTH - 1)
                    .map(|x| (2 * x + side) as u32)
                    .chain([(2 * WIDTH + i % 2) as u32])
                    .collect()
            })
            .collect();
        let serial = Meter::new(None);
        let serial_limits = proj_limits(1);
        let mut dag = TargetDag::new(&serial, &serial_limits).unwrap();
        let start = dag.nodes.len();
        dag.nodes
            .extend((0..cols.len() as u32).map(TargetKey::CoreClass));
        let first = dag.nodes.len();
        let mut expected = Vec::new();
        for (a, left) in cols.iter().take(GROUP).enumerate() {
            for (b, right) in cols.iter().enumerate().skip(GROUP) {
                dag.nodes.push(TargetKey::Inter(vec![
                    (start + a) as u32,
                    (start + b) as u32,
                ]));
                let row = intersect_sorted_admitted(left, right, &serial, &serial_limits).unwrap();
                expected.push((false, row));
            }
        }
        assert_eq!(
            expected.iter().filter(|(_, r)| r.is_empty()).count(),
            GROUP * GROUP / 2
        );

        let live = vec_bytes(&cols) + cols.iter().map(vec_bytes).sum::<usize>();
        let cap = live + 64 * 1024;
        let limits = Limits {
            max_memory: Some(cap),
            ..proj_limits(4)
        };
        let accept = |n| n <= cap;
        let meter = Meter::new_with_live(Some(&accept), live);
        let output = reconstruct::targets(
            &dag,
            (&[false; 2 * GROUP], &cols),
            (&[], &[]),
            &meter,
            &limits,
        )
        .expect("compact intersections must fit without serial fallback");
        let rows = &output.rows[first..];
        assert_eq!(
            format!("{rows:?}").as_bytes(),
            format!("{expected:?}").as_bytes()
        );
        let payload = rows.iter().map(|(_, row)| vec_bytes(row)).sum::<usize>();
        assert_eq!(payload, GROUP * GROUP / 2 * size_of::<u32>());
        assert_eq!(meter.live(), live + vec_bytes(&output.rows) + payload);
        assert!(meter.peak() <= cap);
        let cloned = GROUP * GROUP * WIDTH * size_of::<u32>();
        assert!(meter.peak() - live < cloned / 100);

        let short = |n| n < meter.peak();
        let retry = Meter::new_with_live(Some(&short), live);
        assert!(
            reconstruct::targets(
                &dag,
                (&[false; 2 * GROUP], &cols),
                (&[], &[]),
                &retry,
                &limits,
            )
            .is_none()
        );
        assert_eq!(retry.live(), live);

        // Allocation failure after meter admission must fall back cleanly and
        // refund both scratch and payload charges.
        let _alloc_lock = reconstruct::FAIL_LEVEL_ALLOC_LOCK
            .write()
            .unwrap_or_else(|e| e.into_inner());
        reconstruct::IN_ALLOC_FAIL_TEST.with(|f| f.set(true));
        for nth in [1usize, 2, 3, 7, 12] {
            let alloc_fail = Meter::new_with_live(Some(&accept), live);
            reconstruct::FAIL_LEVEL_ALLOC.store(nth, std::sync::atomic::Ordering::Release);
            let res = reconstruct::targets(
                &dag,
                (&[false; 2 * GROUP], &cols),
                (&[], &[]),
                &alloc_fail,
                &limits,
            );
            reconstruct::FAIL_LEVEL_ALLOC.store(0, std::sync::atomic::Ordering::Release);
            assert!(res.is_none(), "nth={nth} must fall back on alloc failure");
            assert_eq!(alloc_fail.live(), live, "nth={nth} must refund all charges");
        }
        reconstruct::IN_ALLOC_FAIL_TEST.with(|f| f.set(false));
    }

    #[test]
    fn sparse_closure_matches_tarjan_and_rolls_back_refusals() {
        let limits = proj_limits(4);
        let original = vec![
            (false, vec![1, 2]),
            (false, vec![0, 3]),
            (false, vec![4]),
            (false, vec![4]),
            (true, vec![]),
            (false, vec![6]),
            (false, vec![5]),
            (false, vec![]),
        ];
        let live =
            |rows: &[(bool, Vec<u32>)]| rows.iter().map(|(_, row)| vec_bytes(row)).sum::<usize>();
        for top in [&[][..], &[5][..], &[0, 1][..]] {
            let mut expected = original.clone();
            let closed =
                taxonomy::close_rows_admitted(&mut expected, top, &|| false, &|_| Ok(())).unwrap();
            let mut actual = original.clone();
            let meter = Meter::new_with_live(None, live(&actual));
            let got = reconstruct::close(&mut actual, top, &meter, &limits).unwrap();
            assert_eq!((actual.as_slice(), &got), (expected.as_slice(), &closed));
            assert_eq!(meter.mark(), live(&actual) + vec_bytes(&got));
            let cap = meter.peak() - 1;
            let mut retry = original.clone();
            let accept = |n| n <= cap;
            let meter = Meter::new_with_live(Some(&accept), live(&retry));
            assert!(reconstruct::close(&mut retry, top, &meter, &limits).is_none());
            assert_eq!(retry, original);
            assert_eq!(meter.mark(), live(&retry));
        }

        let mut wide = vec![(false, Vec::new()); 4100];
        wide[0].1 = (0..4100).collect();
        let meter = Meter::new_with_live(None, live(&wide));
        assert!(reconstruct::close(&mut wide, &[], &meter, &limits).is_none());
        assert_eq!(wide[0].1.len(), 4100);
        assert_eq!(meter.mark(), live(&wide));
    }

    #[test]
    fn differential_three_layer_definitions_intersections_unions_and_existentials() {
        let ofn = r#"
Prefix(:=<http://ex.org/>)
Prefix(owl:=<http://www.w3.org/2002/07/owl#>)
Ontology(
  SubClassOf(:A :B)
  SubClassOf(:B :C)
  SubClassOf(:D :E)
  SubClassOf(:X ObjectSomeValuesFrom(:r :A))
  SubClassOf(:Y ObjectSomeValuesFrom(:s :B))
  SubObjectPropertyOf(:r :s)
  TransitiveObjectProperty(:s)
  InverseObjectProperties(:s :s_inv)
  SubClassOf(:Z ObjectSomeValuesFrom(:r ObjectSomeValuesFrom(:s :A)))
  SubClassOf(:W :B)
  SubClassOf(:W :D)

  # Layer 0 projected definitions (depend only on core classes)
  EquivalentClasses(:L0_ExA ObjectSomeValuesFrom(:r :A))
  EquivalentClasses(:L0_ExB ObjectSomeValuesFrom(:s :B))
  EquivalentClasses(:L0_ExC ObjectSomeValuesFrom(:s :C))
  EquivalentClasses(:L0_IntBD ObjectIntersectionOf(:B :D))
  EquivalentClasses(:L0_UniBC ObjectUnionOf(:B :D))

  # Layer 1 projected definitions (depend on Layer 0 + inline existentials)
  EquivalentClasses(:L1_NestEx ObjectSomeValuesFrom(:r :L0_ExB))
  EquivalentClasses(:L1_IntEx ObjectIntersectionOf(:L0_ExA :L0_ExC ObjectSomeValuesFrom(:s :C)))
  EquivalentClasses(:L1_UniEx ObjectUnionOf(:L0_ExA :L0_ExB))
  EquivalentClasses(:L1_SrcInt ObjectIntersectionOf(:B :D :L0_UniBC))

  # Layer 2 projected definitions (depend on Layer 1)
  EquivalentClasses(:L2_TopInt ObjectIntersectionOf(:L1_IntEx :L1_UniEx))
  EquivalentClasses(:L2_Nest2 ObjectSomeValuesFrom(:s :L1_NestEx))
  EquivalentClasses(:L2_UniTop ObjectUnionOf(:L1_IntEx :L1_SrcInt))
)
"#;
        let (_sat, out) = assert_differential_eq(ofn, true);
        let c = |n: &str| Class::new(format!("http://ex.org/{n}"));
        assert!(out.taxonomy.is_subclass(&c("X"), &c("L0_ExB")));
        assert!(out.taxonomy.is_subclass(&c("L0_ExA"), &c("L0_ExB")));
        assert!(out.taxonomy.is_subclass(&c("Z"), &c("L1_NestEx")));
        assert!(out.taxonomy.is_subclass(&c("L0_ExA"), &c("L2_TopInt")));
        assert!(out.taxonomy.is_subclass(&c("W"), &c("L0_IntBD")));
        assert!(out.taxonomy.is_subclass(&c("L1_SrcInt"), &c("L0_UniBC")));
        assert!(out.taxonomy.is_subclass(&c("L1_IntEx"), &c("L2_UniTop")));
        assert!(out.taxonomy.is_subclass(&c("L1_SrcInt"), &c("L2_UniTop")));
        assert!(!out.taxonomy.is_subclass(&c("L2_UniTop"), &c("L0_UniBC")));
    }

    #[test]
    fn differential_duplicate_definitions_and_cycles_stay_in_core() {
        let ofn = r#"
Prefix(:=<http://ex.org/>)
Prefix(owl:=<http://www.w3.org/2002/07/owl#>)
Ontology(
  SubClassOf(:Base1 :Base2)
  # Duplicate definitions for :Dup (must stay anchored in core)
  EquivalentClasses(:Dup ObjectIntersectionOf(:Base1 :Tag))
  EquivalentClasses(:Dup ObjectSomeValuesFrom(:r :Base2))
  # Direct self-cycle (must stay anchored in core)
  EquivalentClasses(:SelfCyc ObjectSomeValuesFrom(:r :SelfCyc))
  # Mutual 2-cycle (must stay anchored in core)
  EquivalentClasses(:CycA ObjectSomeValuesFrom(:r :CycB))
  EquivalentClasses(:CycB ObjectSomeValuesFrom(:s :CycA))
  # Acyclic projected definitions layered ON TOP of cyclic/duplicate core classes
  EquivalentClasses(:AboveCyc ObjectIntersectionOf(:CycA :Base2))
  EquivalentClasses(:AboveDup ObjectSomeValuesFrom(:r :Dup))
)
"#;
        assert_differential_eq(ofn, true);
    }

    #[test]
    fn differential_disjunctive_core_entailing_union_without_individual_disjuncts() {
        let ofn = r#"
Prefix(:=<http://ex.org/>)
Prefix(owl:=<http://www.w3.org/2002/07/owl#>)
Ontology(
  SubClassOf(:A ObjectUnionOf(:B :C))
  SubClassOf(:X ObjectSomeValuesFrom(:r :A))
  # Projected target union and nested existential union
  EquivalentClasses(:U ObjectUnionOf(:B :C))
  EquivalentClasses(:ExB ObjectSomeValuesFrom(:r :B))
  EquivalentClasses(:ExC ObjectSomeValuesFrom(:r :C))
  EquivalentClasses(:ExU ObjectUnionOf(:ExB :ExC))
  EquivalentClasses(:SrcExA ObjectSomeValuesFrom(:r :A))
)
"#;
        let (_sat, out) = assert_differential_eq(ofn, true);
        let c = |n: &str| Class::new(format!("http://ex.org/{n}"));
        // Core A <= U even though A </= B and A </= C!
        assert!(out.taxonomy.is_subclass(&c("A"), &c("U")));
        assert!(!out.taxonomy.is_subclass(&c("A"), &c("B")));
        assert!(!out.taxonomy.is_subclass(&c("A"), &c("C")));
        // Nested disjunctive existential: X <= ExU and SrcExA <= ExU without hitting ExB or ExC!
        assert!(out.taxonomy.is_subclass(&c("X"), &c("ExU")));
        assert!(out.taxonomy.is_subclass(&c("SrcExA"), &c("ExU")));
        assert!(!out.taxonomy.is_subclass(&c("SrcExA"), &c("ExB")));
        assert!(!out.taxonomy.is_subclass(&c("SrcExA"), &c("ExC")));
    }

    #[test]
    fn differential_source_intersection_triggers_multi_premise_core_rule() {
        let ofn = r#"
Prefix(:=<http://ex.org/>)
Prefix(owl:=<http://www.w3.org/2002/07/owl#>)
Ontology(
  SubClassOf(ObjectIntersectionOf(:A :B) :C)
  SubClassOf(:C :D)
  EquivalentClasses(:AB ObjectIntersectionOf(:A :B))
  EquivalentClasses(:ExAB ObjectSomeValuesFrom(:r :AB))
  EquivalentClasses(:ExD ObjectSomeValuesFrom(:r :D))
)
"#;
        let (_sat, out) = assert_differential_eq(ofn, true);
        let c = |n: &str| Class::new(format!("http://ex.org/{n}"));
        assert!(out.taxonomy.is_subclass(&c("AB"), &c("D")));
        assert!(out.taxonomy.is_subclass(&c("ExAB"), &c("ExD")));
    }

    #[test]
    fn detached_assertions_admitted_with_chain_and_exact_two_cardinality() {
        let ofn = r#"
Prefix(:=<http://ex.org/>)
Prefix(owl:=<http://www.w3.org/2002/07/owl#>)
Ontology(
  Declaration(ObjectProperty(:p))
  Declaration(ObjectProperty(:part))
  Declaration(ObjectProperty(:conn))
  SubObjectPropertyOf(ObjectPropertyChain(:p :part) :p)
  TransitiveObjectProperty(:part)
  SubClassOf(:A :B)
  # Exact-2 cardinality satisfied on the 2-element full model (two distinct witnesses including self)
  EquivalentClasses(:TwoConn ObjectIntersectionOf(
    ObjectMaxCardinality(2 :conn :B)
    ObjectMinCardinality(2 :conn :B)
    :A
  ))
  SubClassOf(:ExactTwo ObjectExactCardinality(2 :conn :B))
  EquivalentClasses(:ProjEx ObjectSomeValuesFrom(:part :A))
  EquivalentClasses(:ProjInt ObjectIntersectionOf(:ProjEx :B))
  ClassAssertion(ObjectSomeValuesFrom(:p :A) :i1)
  ClassAssertion(ObjectSomeValuesFrom(:p :B) :i1)
  ClassAssertion(ObjectSomeValuesFrom(:p :TwoConn) :i2)
  Declaration(NamedIndividual(:i3))
)
"#;
        let (sat, out) = assert_differential_eq(ofn, true);
        assert!(out.consistent);
        let real = sat.realization().expect("realization");
        let names: Vec<_> = real.types.iter().map(|(i, _)| i.as_str()).collect();
        assert_eq!(
            names,
            ["http://ex.org/i1", "http://ex.org/i2", "http://ex.org/i3"]
        );
        for (_, ts) in &real.types {
            assert_eq!(ts, &[Class::thing()]);
        }
    }

    #[test]
    fn projected_declared_individual_at_the_detachment_threshold() {
        use std::fmt::Write;
        let ghost = NamedIndividual::new("urn:decl:ghost");
        let every = Class::new("urn:decl:Every");
        let mut ofn = String::from(
            "Prefix(:=<urn:decl:>) Prefix(owl:=<http://www.w3.org/2002/07/owl#>)
             Ontology(Declaration(NamedIndividual(:ghost)) Declaration(NamedIndividual(:i0))
             SubClassOf(owl:Thing :Every) ",
        );
        for i in 0..1024 {
            write!(ofn, "ClassAssertion(ObjectSomeValuesFrom(:p :F) :i{i}) ").unwrap();
            if !matches!(i, 0 | 1022 | 1023) {
                continue;
            }
            let text = format!("{ofn})");
            let doc = ofn_read::parse(&text).unwrap();
            let rows: Vec<_> = doc.axioms.iter().map(|a| &a.kind).collect();
            let mut base = Saturation::new();
            let reference = base.classify(&rows, None, &base_limits(1)).unwrap();
            assert!(reference.complete && reference.consistent);
            let mut sat = Saturation::new();
            let limits = if i == 0 {
                proj_limits(1)
            } else {
                Limits::default()
            };
            let out = sat.classify(&rows, None, &limits).unwrap();
            assert!(out.complete && out.consistent);
            assert_eq!(sat.projected, i != 1022);
            assert_eq!(out.taxonomy, reference.taxonomy);
            assert_eq!(sat.realization(), base.realization());
            let real = sat.realization().unwrap();
            assert_eq!(real.types.len(), i + 2);
            assert!(real.types.windows(2).all(|w| w[0].0 < w[1].0));
            assert_eq!(real.types[0].0, ghost);
            let mut expected = vec![Class::thing(), every.clone()];
            expected.sort();
            assert!(real.types.iter().all(|(_, ts)| ts == &expected));
            let mut visited = BTreeMap::new();
            assert_eq!(
                sat.visit_realization(&mut |name, types| {
                    let mut ts: Vec<_> = types.map(Class::new).collect();
                    ts.sort();
                    ts.dedup();
                    assert!(visited.insert(name.to_owned(), ts).is_none());
                    true
                }),
                Some(Some(true))
            );
            assert_eq!(visited.len(), i + 2);
            assert_eq!(visited.get(ghost.as_str()), Some(&expected));
            for c in [Class::thing(), every.clone()] {
                let names = sat.describe(&c).unwrap().instances;
                assert_eq!(names.len(), i + 2);
                assert!(names.contains(&ghost));
            }
            assert!(
                sat.describe(&Class::new("urn:decl:F"))
                    .unwrap()
                    .instances
                    .is_empty()
            );
        }
    }

    #[test]
    fn counterexample_two_element_self_witness_irreflexive_and_max_one() {
        // Irreflexive + ExactCardinality(2) fails on 2-element full model because self-loop is forbidden.
        let ofn_irref = r#"
Prefix(:=<http://ex.org/>)
Prefix(owl:=<http://www.w3.org/2002/07/owl#>)
Ontology(
  IrreflexiveObjectProperty(:r)
  SubClassOf(:A ObjectExactCardinality(2 :r :A))
  ClassAssertion(ObjectSomeValuesFrom(:p :A) :a)
)
"#;
        assert_differential_eq(ofn_irref, false);

        // MaxCardinality(1) fails on 2-element full model (each element has 2 successors).
        let ofn_max1 = r#"
Prefix(:=<http://ex.org/>)
Prefix(owl:=<http://www.w3.org/2002/07/owl#>)
Ontology(
  SubClassOf(:A ObjectMaxCardinality(1 :r :B))
  ClassAssertion(ObjectSomeValuesFrom(:p :A) :a)
)
"#;
        assert_differential_eq(ofn_max1, false);

        // Explicit self-disjointness (`∃r.Self ⊑ ⊥`) fails on 2-element full model.
        let ofn_noself = r#"
Prefix(:=<http://ex.org/>)
Prefix(owl:=<http://www.w3.org/2002/07/owl#>)
Ontology(
  SubClassOf(ObjectHasSelf(:r) owl:Nothing)
  SubClassOf(:A :B)
  ClassAssertion(ObjectSomeValuesFrom(:p :A) :a)
)
"#;
        assert_differential_eq(ofn_noself, false);
    }

    #[test]
    fn counterexample_inverse_predecessor_changing_filler_withdraws_detached_certificate() {
        let ofn = r#"
Prefix(:=<http://ex.org/>)
Prefix(owl:=<http://www.w3.org/2002/07/owl#>)
Ontology(
  InverseObjectProperties(:p :p_inv)
  SubClassOf(:F ObjectAllValuesFrom(:p_inv :Derived))
  ClassAssertion(ObjectSomeValuesFrom(:p :F) :a)
)
"#;
        let (sat, out) = assert_differential_eq(ofn, false);
        assert!(out.consistent);
        let d = sat
            .describe(&Class::new("http://ex.org/Derived"))
            .expect("describe Derived");
        assert!(
            d.instances
                .contains(&NamedIndividual::new("http://ex.org/a")),
            "inverse predecessor must derive :Derived(:a)"
        );
    }

    #[test]
    fn counterexample_chain_with_intermediate_witness_into_other_role_withdraws_certificate() {
        let ofn = r#"
Prefix(:=<http://ex.org/>)
Prefix(owl:=<http://www.w3.org/2002/07/owl#>)
Ontology(
  SubObjectPropertyOf(ObjectPropertyChain(:p :q) :s)
  SubClassOf(:F ObjectSomeValuesFrom(:q :G))
  ObjectPropertyDomain(:s :Derived)
  ClassAssertion(ObjectSomeValuesFrom(:p :F) :a)
)
"#;
        let (sat, out) = assert_differential_eq(ofn, false);
        assert!(out.consistent);
        let d = sat
            .describe(&Class::new("http://ex.org/Derived"))
            .expect("describe Derived");
        assert!(
            d.instances
                .contains(&NamedIndividual::new("http://ex.org/a")),
            "chain :p o :q <= :s with domain :Derived must derive :Derived(:a)"
        );
    }

    #[test]
    fn counterexample_local_forall_on_detached_or_unsat_role() {
        // Local ∀p.C on detached role p must withdraw certificate!
        let ofn_on_p = r#"
Prefix(:=<http://ex.org/>)
Prefix(owl:=<http://www.w3.org/2002/07/owl#>)
Ontology(
  SubClassOf(owl:Thing ObjectAllValuesFrom(:p :D))
  DisjointClasses(:F :D)
  ClassAssertion(ObjectSomeValuesFrom(:p :F) :a)
)
"#;
        let (_sat, out) = assert_differential_eq(ofn_on_p, false);
        assert!(
            !out.consistent,
            "∀p.D with disjoint F, D and (∃p.F)(a) is inconsistent"
        );

        // Local ∀r.⊥ on another role r fails 2-element model -> withdraws certificate!
        let ofn_forall_bot = r#"
Prefix(:=<http://ex.org/>)
Prefix(owl:=<http://www.w3.org/2002/07/owl#>)
Ontology(
  SubClassOf(:A ObjectAllValuesFrom(:r owl:Nothing))
  SubClassOf(:A ObjectSomeValuesFrom(:r :B))
  ClassAssertion(ObjectSomeValuesFrom(:p :A) :a)
)
"#;
        let (_sat, out) = assert_differential_eq(ofn_forall_bot, false);
        assert!(
            !out.consistent,
            "A <= ∀r.⊥ ⊓ ∃r.B makes A unsat and (∃p.A)(a) inconsistent"
        );

        // Satisfiable local ∀r.C on unrelated role r stays sound and admitted!
        let ofn_forall_ok = r#"
Prefix(:=<http://ex.org/>)
Prefix(owl:=<http://www.w3.org/2002/07/owl#>)
Ontology(
  SubClassOf(:A ObjectAllValuesFrom(:r :C))
  SubClassOf(:B ObjectSomeValuesFrom(:r :D))
  ClassAssertion(ObjectSomeValuesFrom(:p :A) :a)
)
"#;
        assert_differential_eq(ofn_forall_ok, true);
    }

    #[test]
    fn counterexample_functional_successor_merging_withdraws_certificate() {
        let ofn = r#"
Prefix(:=<http://ex.org/>)
Prefix(owl:=<http://www.w3.org/2002/07/owl#>)
Ontology(
  FunctionalObjectProperty(:f)
  SubClassOf(:A ObjectSomeValuesFrom(:f :X))
  SubClassOf(:A ObjectSomeValuesFrom(:f :Y))
  DisjointClasses(:X :Y)
  ClassAssertion(ObjectSomeValuesFrom(:p :A) :a)
)
"#;
        let (_sat, out) = assert_differential_eq(ofn, false);
        assert!(
            !out.consistent,
            "functional merging makes A unsat and (∃p.A)(a) inconsistent"
        );
    }

    #[test]
    fn counterexample_detached_assertion_with_unsatisfiable_filler_is_inconsistent() {
        // Explicit owl:Nothing
        let ofn_bot = r#"
Prefix(:=<http://ex.org/>)
Prefix(owl:=<http://www.w3.org/2002/07/owl#>)
Ontology(
  SubClassOf(:Bad owl:Nothing)
  ClassAssertion(ObjectSomeValuesFrom(:p :Bad) :a)
)
"#;
        let (_sat, out) = assert_differential_eq(ofn_bot, false);
        assert!(!out.consistent);

        // Indirect unsatisfiability via disjoint superclasses
        let ofn_disj = r#"
Prefix(:=<http://ex.org/>)
Prefix(owl:=<http://www.w3.org/2002/07/owl#>)
Ontology(
  SubClassOf(:Bad :X)
  SubClassOf(:Bad :Y)
  DisjointClasses(:X :Y)
  ClassAssertion(ObjectSomeValuesFrom(:p :Bad) :a)
)
"#;
        let (_sat, out) = assert_differential_eq(ofn_disj, false);
        assert!(!out.consistent);
    }

    #[test]
    fn incremental_edits_revalidate_domain_on_p_and_nominals() {
        let base_ofn = r#"
Prefix(:=<http://ex.org/>)
Prefix(owl:=<http://www.w3.org/2002/07/owl#>)
Ontology(
  Declaration(ObjectProperty(:p))
  Declaration(Class(:D))
  SubObjectPropertyOf(ObjectPropertyChain(:p :q) :p)
  SubClassOf(:A :B)
  EquivalentClasses(:ProjEx ObjectSomeValuesFrom(:q :A))
  ClassAssertion(ObjectSomeValuesFrom(:p :A) :a)
)
"#;
        let doc = ofn_read::parse(base_ofn).unwrap();
        let mut clf = Classifier::new();
        clf.add(&doc.axioms);
        let lim = proj_limits(1);

        // Initial run uses projection and detached ABox: :a only has owl:Thing.
        let out1 = clf.classify(&lim).unwrap();
        assert!(out1.complete && out1.consistent);
        let d_cls = Class::new("http://ex.org/D");
        let a_ind = NamedIndividual::new("http://ex.org/a");
        assert!(
            !clf.describe(&d_cls).unwrap().instances.contains(&a_ind),
            "before adding Domain(p, D), :a is not an instance of :D"
        );

        // Edit 1: Add Domain(p, D) -> must withdraw detached certificate and derive :D(:a)!
        let dom_ax = Axiom::new(AxiomKind::ObjectPropertyDomain(
            ObjectPropertyExpression::Property(ObjectProperty::new("http://ex.org/p")),
            ClassExpression::Class(d_cls.clone()),
        ));
        clf.add([&dom_ax]);
        let out2 = clf.classify(&lim).unwrap();
        assert!(out2.complete && out2.consistent);
        assert!(
            clf.describe(&d_cls).unwrap().instances.contains(&a_ind),
            "after adding Domain(p, D), :a must be an instance of :D"
        );
        let real2 = clf.realization().unwrap();
        let a_types = &real2
            .types
            .iter()
            .find(|(i, _)| i == &a_ind)
            .expect(":a realized")
            .1;
        assert!(a_types.contains(&d_cls));

        // Edit 2: Remove Domain(p, D), add nominal axiom `{:a} <= :D` -> must withdraw detached
        // certificate and still derive :D(:a)!
        clf.remove([&dom_ax]);
        let nom_ax = Axiom::sub_class_of(
            ClassExpression::ObjectOneOf([Individual::Named(a_ind.clone())].into()),
            d_cls.clone(),
        );
        clf.add([&nom_ax]);
        let out3 = clf.classify(&lim).unwrap();
        assert!(out3.complete && out3.consistent);
        assert!(
            clf.describe(&d_cls).unwrap().instances.contains(&a_ind),
            "after adding nominal {{:a}} <= :D, :a must be an instance of :D"
        );

        // Edit 3: Remove nominal axiom -> detached certificate returns and :D(:a) disappears!
        clf.remove([&nom_ax]);
        let out4 = clf.classify(&lim).unwrap();
        assert!(out4.complete && out4.consistent);
        assert!(
            !clf.describe(&d_cls).unwrap().instances.contains(&a_ind),
            "after removing nominal axiom, :a should again only have owl:Thing"
        );
    }

    #[test]
    fn differential_retained_core_individuals_with_projected_definitions() {
        let ofn = r#"
Prefix(:=<http://ex.org/>)
Prefix(owl:=<http://www.w3.org/2002/07/owl#>)
Ontology(
  SubClassOf(:A :B)
  SubClassOf(:B ObjectSomeValuesFrom(:r :C))
  Declaration(NamedIndividual(:ghost))
  Declaration(NamedIndividual(:ind1))
  ClassAssertion(:A :ind1)
  ClassAssertion(:C :ind2)
  # Projected definitions over core
  EquivalentClasses(:ExC ObjectSomeValuesFrom(:r :C))
  EquivalentClasses(:BAndExC ObjectIntersectionOf(:B :ExC))
  EquivalentClasses(:BOrC ObjectUnionOf(:B :C))
)
"#;
        let (sat, out) = assert_differential_eq(ofn, true);
        assert!(out.consistent);
        let ghost = NamedIndividual::new("http://ex.org/ghost");
        assert!(
            sat.describe(&Class::thing())
                .unwrap()
                .instances
                .contains(&ghost)
        );
        assert!(
            sat.realization()
                .unwrap()
                .types
                .iter()
                .any(|(n, ts)| *n == ghost && ts == &[Class::thing()])
        );
        let ind1 = NamedIndividual::new("http://ex.org/ind1");
        let desc = sat
            .describe(&Class::new("http://ex.org/BAndExC"))
            .expect("describe BAndExC");
        assert!(desc.instances.contains(&ind1));
    }

    #[test]
    fn differential_inconsistent_core_preserves_all_projected_classes_and_individuals() {
        let ofn = r#"
Prefix(:=<http://ex.org/>)
Prefix(owl:=<http://www.w3.org/2002/07/owl#>)
Ontology(
  SubClassOf(owl:Thing owl:Nothing)
  SubClassOf(:A :B)
  EquivalentClasses(:ProjEx ObjectSomeValuesFrom(:r :A))
  Declaration(NamedIndividual(:ghost))
  ClassAssertion(:A :ind1)
)
"#;
        let (sat, out) = assert_differential_eq(ofn, true);
        assert!(!out.consistent);
        assert!(
            sat.realization()
                .unwrap()
                .types
                .iter()
                .any(|(n, ts)| n.as_str() == "http://ex.org/ghost" && ts.is_empty())
        );
        assert!(out.taxonomy.top().classes.is_empty());
        assert!(
            out.taxonomy
                .bottom()
                .classes
                .contains(&Class::new("http://ex.org/ProjEx"))
        );
    }

    #[test]
    fn differential_generated_three_layer_and_production_threshold() {
        // Generate > 64 projected definitions across 3 layers + > 64 detached assertions +
        // disjunctive core + exact-2 cardinality to exercise production auto-activation
        // (`force_projection: false`).
        let mut s = String::from(
            "Prefix(:=<http://ex.org/gen/>)\nPrefix(owl:=<http://www.w3.org/2002/07/owl#>)\nOntology(\n",
        );
        s.push_str("  Declaration(ObjectProperty(:p))\n");
        s.push_str("  Declaration(ObjectProperty(:r))\n");
        s.push_str("  Declaration(ObjectProperty(:q))\n");
        s.push_str("  Declaration(ObjectProperty(:conn))\n");
        s.push_str("  SubObjectPropertyOf(ObjectPropertyChain(:p :q) :p)\n");
        s.push_str("  SubObjectPropertyOf(:r :q)\n");
        s.push_str("  TransitiveObjectProperty(:q)\n");
        s.push_str("  SubClassOf(:C0 ObjectUnionOf(:C1 :C2))\n");
        s.push_str("  SubClassOf(:C3 ObjectExactCardinality(2 :conn :C4))\n");
        for i in 0..8 {
            s.push_str(&format!("  SubClassOf(:C{i} :C{})\n", i + 1));
            s.push_str(&format!(
                "  SubClassOf(:S{i} ObjectSomeValuesFrom(:r :C{i}))\n"
            ));
        }
        // Layer 0: 120 existentials + 20 unions
        for i in 0..120 {
            let role = if i % 2 == 0 { ":r" } else { ":q" };
            let c = i % 9;
            s.push_str(&format!(
                "  EquivalentClasses(:P0_E{i} ObjectSomeValuesFrom({role} :C{c}))\n"
            ));
        }
        for i in 0..20 {
            s.push_str(&format!(
                "  EquivalentClasses(:P0_U{i} ObjectUnionOf(:C{} :C{}))\n",
                (i % 7) + 1,
                (i % 7) + 2
            ));
        }
        // Layer 1: 80 intersections (including inline existentials) + 30 nested existentials
        for i in 0..80 {
            s.push_str(&format!(
                "  EquivalentClasses(:P1_I{i} ObjectIntersectionOf(:P0_E{i} :C{} ObjectSomeValuesFrom(:q :C{})))\n",
                (i % 8) + 1,
                (i % 7) + 2
            ));
        }
        for i in 0..30 {
            s.push_str(&format!(
                "  EquivalentClasses(:P1_NE{i} ObjectSomeValuesFrom(:r :P0_E{i}))\n"
            ));
        }
        // Layer 2: 30 combinations of Layer 1 (total = 280 projected defs >= 256)
        for i in 0..30 {
            s.push_str(&format!(
                "  EquivalentClasses(:P2_M{i} ObjectIntersectionOf(:P1_I{i} :P0_U{}))\n",
                i % 20
            ));
        }
        // 270 detached assertions (>= 256)
        for i in 0..270 {
            s.push_str(&format!(
                "  ClassAssertion(ObjectSomeValuesFrom(:p :C{}) :ind{i})\n",
                i % 9
            ));
        }
        s.push_str(")\n");

        let doc = ofn_read::parse(&s).unwrap();
        let rows: Vec<&K> = doc.axioms.iter().map(|a| &a.kind).collect();

        // Production limits (`force_projection: false`, `no_projection: false`) must auto-activate!
        let mut prod_sat = Saturation::new();
        let prod_out = prod_sat
            .classify(
                &rows,
                None,
                &Limits {
                    threads: 4,
                    force_projection: false,
                    no_projection: false,
                    bounds: true,
                    ..Limits::default()
                },
            )
            .expect("prod classify");
        assert!(prod_out.complete && prod_out.consistent);
        assert!(
            prod_sat.projected,
            "production thresholds must auto-activate definition projection"
        );

        let mut base_sat = Saturation::new();
        let base_out = base_sat
            .classify(&rows, None, &base_limits(4))
            .expect("baseline classify");
        assert!(base_out.complete);
        assert_eq!(prod_out.taxonomy, base_out.taxonomy);
        assert_eq!(prod_sat.realization(), base_sat.realization());
        assert!(prod_out.taxonomy.is_subclass(
            &Class::new("http://ex.org/gen/C0"),
            &Class::new("http://ex.org/gen/P0_U0")
        ));
    }

    #[test]
    fn property_hierarchy_visit_preserved_under_projection() {
        let ofn = r#"
Prefix(:=<http://ex.org/>)
Prefix(owl:=<http://www.w3.org/2002/07/owl#>)
Ontology(
  SubObjectPropertyOf(:r1 :r2)
  SubObjectPropertyOf(:r2 :r3)
  SubClassOf(:A ObjectSomeValuesFrom(:r1 :B))
  EquivalentClasses(:P ObjectSomeValuesFrom(:r3 :B))
)
"#;
        let (sat, _out) = assert_differential_eq(ofn, true);
        let mut sups: Vec<String> = Vec::new();
        let done = sat.visit_property_hierarchy(true, &mut |p, _empty, up| {
            if p == "http://ex.org/r1" {
                sups.extend(up.map(str::to_owned));
            }
            true
        });
        assert_eq!(done, Some(true));
        assert!(sups.contains(&"http://ex.org/r2".to_owned()));
        assert!(sups.contains(&"http://ex.org/r3".to_owned()));
    }

    #[test]
    fn differential_top_equivalent_and_unsatisfiable_projected_classes() {
        let ofn = r#"
Prefix(:=<http://ex.org/>)
Prefix(owl:=<http://www.w3.org/2002/07/owl#>)
Ontology(
  SubClassOf(owl:Thing ObjectUnionOf(:A :B))
  DisjointClasses(:C :D)
  SubClassOf(:E :C)
  SubClassOf(:E :D)
  # Projected class equivalent to owl:Thing via disjunctive core
  EquivalentClasses(:TopUnion ObjectUnionOf(:A :B))
  EquivalentClasses(:TopInter ObjectIntersectionOf(:TopUnion owl:Thing))
  # Projected unsatisfiable classes (direct intersection and nested existential)
  EquivalentClasses(:UnsatInter ObjectIntersectionOf(:C :D))
  EquivalentClasses(:UnsatEx ObjectSomeValuesFrom(:r :UnsatInter))
  EquivalentClasses(:UnsatUnion ObjectUnionOf(:UnsatInter :E))
  EquivalentClasses(:MixedUnion ObjectUnionOf(:UnsatInter :A))
)
"#;
        let (_sat, out) = assert_differential_eq(ofn, true);
        let c = |n: &str| Class::new(format!("http://ex.org/{n}"));
        assert!(out.taxonomy.top().classes.contains(&c("TopUnion")));
        assert!(out.taxonomy.top().classes.contains(&c("TopInter")));
        assert!(out.taxonomy.bottom().classes.contains(&c("UnsatInter")));
        assert!(out.taxonomy.bottom().classes.contains(&c("UnsatEx")));
        assert!(out.taxonomy.bottom().classes.contains(&c("UnsatUnion")));
        assert_eq!(
            out.taxonomy.node_of(&c("MixedUnion")),
            out.taxonomy.node_of(&c("A"))
        );
    }

    #[test]
    fn p1_1_detached_certificate_rejects_short_circuited_nominal_top_role_and_has_value() {
        // 1. Union with nominal `{:a}` after a true disjunct `:A` must NOT drop `D(a)`.
        let ofn_nominal = r#"
Prefix(:=<http://ex.org/>)
Prefix(owl:=<http://www.w3.org/2002/07/owl#>)
Ontology(
  SubClassOf(ObjectUnionOf(:A ObjectOneOf(:a)) :D)
  ClassAssertion(ObjectSomeValuesFrom(:p :F) :a)
)
"#;
        let (sat_nom, out_nom) = assert_differential_eq(ofn_nominal, false);
        assert!(out_nom.consistent);
        let d_cls = Class::new("http://ex.org/D");
        let a_ind = NamedIndividual::new("http://ex.org/a");
        assert!(
            sat_nom
                .describe(&d_cls)
                .expect("describe D")
                .instances
                .contains(&a_ind),
            "D(a) must be derived when ObjectOneOf(:a) appears in a union"
        );

        // 2. Union with `owl:topObjectProperty` after a true disjunct `:A` must NOT miss `D ≡ owl:Thing`.
        let ofn_top_prop = r#"
Prefix(:=<http://ex.org/>)
Prefix(owl:=<http://www.w3.org/2002/07/owl#>)
Ontology(
  SubClassOf(ObjectUnionOf(:A ObjectSomeValuesFrom(owl:topObjectProperty :F)) :D)
  ClassAssertion(ObjectSomeValuesFrom(:p :F) :a)
)
"#;
        let (_sat_top, out_top) = assert_differential_eq(ofn_top_prop, false);
        assert!(out_top.consistent);
        assert!(
            out_top.taxonomy.top().classes.contains(&d_cls),
            "D must be equivalent to owl:Thing via owl:topObjectProperty existential"
        );

        // 3. Intersection with `owl:Nothing` before `ObjectOneOf(:a)` must also decline.
        let ofn_inter_nom = r#"
Prefix(:=<http://ex.org/>)
Prefix(owl:=<http://www.w3.org/2002/07/owl#>)
Ontology(
  SubClassOf(ObjectIntersectionOf(owl:Nothing ObjectOneOf(:a)) :D)
  ClassAssertion(ObjectSomeValuesFrom(:p :F) :a)
)
"#;
        assert_differential_eq(ofn_inter_nom, false);

        // 4. `ObjectHasValue(:p :a)` must be caught by BOTH role isolation and 2-element validation.
        let mut detached_roles: FxHashSet<&str> = FxHashSet::default();
        detached_roles.insert("http://ex.org/p");
        let has_val_expr = ClassExpression::ObjectHasValue(
            ObjectPropertyExpression::Property(ObjectProperty::new("http://ex.org/p")),
            Individual::Named(a_ind.clone()),
        );
        let mut ops = 0usize;
        assert!(
            expr_mentions_any_role(&has_val_expr, &detached_roles, &mut ops, &Limits::default())
                .expect("role walk"),
            "expr_mentions_any_role must catch ObjectHasValue(p, :a)"
        );
        let ofn_has_val = r#"
Prefix(:=<http://ex.org/>)
Prefix(owl:=<http://www.w3.org/2002/07/owl#>)
Ontology(
  SubClassOf(ObjectUnionOf(:A ObjectHasValue(:p :a)) :D)
  ClassAssertion(ObjectSomeValuesFrom(:p :F) :a)
)
"#;
        assert_differential_eq(ofn_has_val, false);
    }

    #[test]
    fn p1_2_removed_axioms_preserve_core_signature_and_reflexive_rows() {
        // 1. `:A` occurs ONLY inside projected `EquivalentClasses(:B ObjectIntersectionOf(:A owl:Thing))`.
        let ofn_equiv = r#"
Prefix(:=<http://ex.org/>)
Prefix(owl:=<http://www.w3.org/2002/07/owl#>)
Ontology(
  EquivalentClasses(:B ObjectIntersectionOf(:A owl:Thing))
)
"#;
        let (_sat_eq, out_eq) = assert_differential_eq(ofn_equiv, true);
        let a = Class::new("http://ex.org/A");
        let b = Class::new("http://ex.org/B");
        assert!(
            out_eq.taxonomy.node_of(&a).is_some(),
            ":A must remain in taxonomy"
        );
        assert_eq!(
            out_eq.taxonomy.node_of(&a),
            out_eq.taxonomy.node_of(&b),
            ":A and :B must be equivalent"
        );

        // 2. Detached-only ontology where `:F` is undeclared and appears ONLY in `(∃p.F)(a)`.
        let ofn_detached_only = r#"
Prefix(:=<http://ex.org/>)
Prefix(owl:=<http://www.w3.org/2002/07/owl#>)
Ontology(
  ClassAssertion(ObjectSomeValuesFrom(:p :F) :a)
)
"#;
        let (_sat_det, out_det) = assert_differential_eq(ofn_detached_only, true);
        let f = Class::new("http://ex.org/F");
        assert!(
            out_det.taxonomy.node_of(&f).is_some(),
            "undeclared filler :F must remain in taxonomy on detached-only path"
        );
    }

    #[test]
    fn p1_3_deep_definition_chain_refuses_under_tight_memory_cap_with_zero_leak_and_held_stats() {
        // Build a deep chain `D_i ≡ D_{i-1} ⊓ A_i` so flattened DAG operand lists grow quadratically.
        let depth = 120usize;
        let mut ofn = String::from(
            "Prefix(:=<http://ex.org/chain/>)\nPrefix(owl:=<http://www.w3.org/2002/07/owl#>)\nOntology(\n",
        );
        ofn.push_str("  SubClassOf(:A0 :Base)\n");
        ofn.push_str("  EquivalentClasses(:D0 ObjectIntersectionOf(:A0 :Base))\n");
        for i in 1..depth {
            ofn.push_str(&format!(
                "  EquivalentClasses(:D{i} ObjectIntersectionOf(:D{} :A{i}))\n",
                i - 1
            ));
        }
        ofn.push_str(")\n");
        let doc = ofn_read::parse(&ofn).expect("valid chain OFN");
        let rows: Vec<&K> = doc.axioms.iter().map(|a| &a.kind).collect();

        // 1. Direct tight-cap refusal on `definition_projection::classify`:
        //    cap large enough to start planning, too small for quadratic DAG flattening.
        let tight_cap = 32 * 1024;
        let charged = std::sync::Arc::new(AtomicUsize::new(0));
        let charged_ref = charged.clone();
        let tight_limits = Limits {
            threads: 1,
            force_projection: true,
            no_projection: false,
            max_memory: Some(tight_cap),
            charge: Some(std::sync::Arc::new(move |more| {
                let prev = charged_ref.fetch_add(more, Ordering::SeqCst);
                if prev.saturating_add(more) <= tight_cap {
                    true
                } else {
                    charged_ref.fetch_sub(more, Ordering::SeqCst);
                    false
                }
            })),
            ..Limits::default()
        };
        let admitted = std::sync::Arc::new(AtomicUsize::new(0));
        let session = Session {
            limits: &tight_limits,
            admitted: &admitted,
            held: 0,
            peak: std::cell::Cell::new(0),
            defer: std::cell::Cell::new(false),
        };
        let mut sat = Saturation::new();
        let res = classify(&mut sat, &rows, None, &session);
        assert!(
            matches!(res, Ok(None) | Err(Error::Memory { .. })),
            "tight cap must cleanly refuse/decline deep definition chain, got {res:?}"
        );
        assert!(
            charged.load(Ordering::SeqCst) <= tight_cap,
            "charged bytes {} exceeded cap {}",
            charged.load(Ordering::SeqCst),
            tight_cap
        );
        assert!(
            session.peak.get() <= tight_cap,
            "session peak {} exceeded cap {}",
            session.peak.get(),
            tight_cap
        );

        // 2. End-to-end `Classifier::classify` includes held axioms in `Stats::memory`.
        let mut clf = Classifier::new();
        clf.add(&doc.axioms);
        let out = clf.classify(&proj_limits(1)).expect("unbounded classify");
        assert!(out.complete && out.consistent);
        assert!(clf.sat.projected);
        let held_bytes = clf.held_bytes;
        assert!(held_bytes > 0, "Classifier must track held axiom bytes");
        let split_bytes = clf
            .sat
            .split_answer
            .as_ref()
            .expect("split_answer")
            .owned_bytes();
        assert!(
            out.stats.memory >= held_bytes.saturating_add(split_bytes),
            "stats.memory ({}) must include held_bytes ({}) + split_bytes ({})",
            out.stats.memory,
            held_bytes,
            split_bytes
        );

        // 3. Measure exact `build_plan` live bytes vs DAG lowering bytes, then pick a cap
        //    strictly above `build_plan` and strictly below DAG completion so refusal is
        //    guaranteed to fire inside DAG operand/intern-map admission with zero leak.
        let probe_meter = Meter::new(None);
        let plan = build_plan(&rows, &probe_meter, &proj_limits(1))
            .expect("plan")
            .expect("projected plan");
        let plan_peak = probe_meter.peak();
        let cid_map = plan.class_id;
        let mut tdag = TargetDag::new(&probe_meter, &proj_limits(1)).expect("tdag");
        let mut sdag = SourceDag::new(&probe_meter, &proj_limits(1)).expect("sdag");
        let mut dag_ops = 0usize;
        for def in &plan.projected {
            let tid = tdag
                .lower_expr(
                    def.body,
                    &cid_map,
                    &plan.proj_pos,
                    &mut dag_ops,
                    &probe_meter,
                    &proj_limits(1),
                )
                .expect("lower target");
            assert!(probe_meter.push(&mut tdag.proj_target, tid));
            let sid = sdag
                .lower_expr(
                    def.body,
                    &cid_map,
                    &plan.proj_pos,
                    &mut dag_ops,
                    &probe_meter,
                    &proj_limits(1),
                )
                .expect("lower source");
            assert!(probe_meter.push(&mut sdag.proj_source, sid));
        }
        let dag_peak = probe_meter.peak();
        assert!(
            dag_peak > plan_peak,
            "deep definition chain must grow meter peak during DAG lowering ({dag_peak} > {plan_peak})"
        );
        let dag_cap = plan_peak + (dag_peak - plan_peak) / 2;
        let dag_limits = Limits {
            threads: 1,
            force_projection: true,
            no_projection: false,
            max_memory: Some(dag_cap),
            ..Limits::default()
        };
        let dag_admitted = std::sync::Arc::new(AtomicUsize::new(0));
        let dag_session = Session {
            limits: &dag_limits,
            admitted: &dag_admitted,
            held: 0,
            peak: std::cell::Cell::new(0),
            defer: std::cell::Cell::new(false),
        };
        let mut dag_sat = Saturation::new();
        let dag_res = classify(&mut dag_sat, &rows, None, &dag_session);
        assert!(
            matches!(dag_res, Ok(None) | Err(Error::Memory { .. })),
            "mid-DAG cap ({dag_cap}) must cleanly decline deep definition chain, got {dag_res:?}"
        );
        assert!(
            dag_session.peak.get() <= dag_cap,
            "dag_session peak {} exceeded cap {}",
            dag_session.peak.get(),
            dag_cap
        );
    }

    #[test]
    fn p1_4_streaming_visit_realization_early_stop_and_bounded_description_memory() {
        // Build an ontology with N=40 retained individuals and M=40 projected classes where
        // every individual is an instance of every class (`N × M = 1600` memberships).
        let n_inds = 40usize;
        let m_classes = 40usize;
        let mut ofn = String::from(
            "Prefix(:=<http://ex.org/real/>)\nPrefix(owl:=<http://www.w3.org/2002/07/owl#>)\nOntology(\n",
        );
        ofn.push_str("  SubClassOf(:Seed ObjectSomeValuesFrom(:r :Filler))\n");
        for c in 0..m_classes {
            ofn.push_str(&format!("  SubClassOf(:Seed :Core{c})\n"));
            ofn.push_str(&format!(
                "  EquivalentClasses(:Proj{c} ObjectIntersectionOf(:Core{c} ObjectSomeValuesFrom(:r :Filler)))\n"
            ));
        }
        for i in 0..n_inds {
            ofn.push_str(&format!("  ClassAssertion(:Seed :ind{i:02})\n"));
        }
        ofn.push_str(")\n");

        let (sat, out) = assert_differential_eq(&ofn, true);
        assert!(out.consistent);

        // 1. Visitor stopping after the first individual visits strictly 1 row and returns Some(None).
        let mut seen_inds: Vec<(String, Vec<String>)> = Vec::new();
        let stopped = sat.visit_realization(&mut |ind, types| {
            let mut ts: Vec<String> = types.map(str::to_owned).collect();
            ts.sort();
            ts.dedup();
            seen_inds.push((ind.to_owned(), ts));
            false
        });
        assert_eq!(stopped, Some(None), "early stop must return Some(None)");
        assert_eq!(seen_inds.len(), 1, "visitor stopped after first individual");

        let full = sat.realization().expect("full realization");
        assert_eq!(full.types.len(), n_inds);
        let expected_first_types: Vec<String> = full.types[0]
            .1
            .iter()
            .map(|c| c.as_str().to_owned())
            .collect();
        assert_eq!(seen_inds[0].0, full.types[0].0.as_str());
        assert_eq!(seen_inds[0].1, expected_first_types);

        // 2. `description_memory()` bounds streaming scratch accurately and stays O(N + M),
        //    strictly below the materialized `N × M` `Realization` clone cost.
        let split = sat.split_answer.as_ref().expect("split_answer");
        let desc_mem = sat.description_memory();
        let scratch = split.visit_realization_scratch_bytes();
        assert!(
            desc_mem >= scratch,
            "description_memory ({desc_mem}) must bound streaming scratch ({scratch})"
        );
        let materialized_bytes: usize = full
            .types
            .iter()
            .map(|(i, cs)| {
                std::mem::size_of::<(NamedIndividual, Vec<Class>)>()
                    + i.as_str().len()
                    + cs.len() * std::mem::size_of::<Class>()
                    + cs.iter().map(|c| c.as_str().len()).sum::<usize>()
            })
            .sum();
        assert!(
            desc_mem < materialized_bytes,
            "description_memory ({desc_mem}) must reflect bounded O(N+M) scratch, not full N*M realization ({materialized_bytes})"
        );
    }

    #[test]
    fn p2_1_property_hierarchy_preserves_roles_from_removed_projected_and_detached_axioms() {
        let ofn = r#"
Prefix(:=<http://ex.org/>)
Prefix(owl:=<http://www.w3.org/2002/07/owl#>)
Ontology(
  SubClassOf(:A :B)
  EquivalentClasses(:ProjOnly ObjectSomeValuesFrom(:r_proj_only :A))
  ClassAssertion(ObjectSomeValuesFrom(:p_det_only :B) :a)
)
"#;
        let (sat, _out) = assert_differential_eq(ofn, true);
        let mut visited_roles: Vec<String> = Vec::new();
        let done = sat.visit_property_hierarchy(true, &mut |p, _empty, _up| {
            visited_roles.push(p.to_owned());
            true
        });
        assert_eq!(done, Some(true));
        assert!(
            visited_roles.contains(&"http://ex.org/r_proj_only".to_owned()),
            "projected-only role :r_proj_only must be preserved in visit_property_hierarchy: {visited_roles:?}"
        );
        assert!(
            visited_roles.contains(&"http://ex.org/p_det_only".to_owned()),
            "detached-only role :p_det_only must be preserved in visit_property_hierarchy: {visited_roles:?}"
        );
    }

    #[test]
    fn p2_2_cancellation_polled_in_chain_check_simplification_and_hierarchy_walks() {
        let cancelled = Limits {
            cancelled: Some(std::sync::Arc::new(|| true)),
            ..proj_limits(1)
        };

        // 1. Wide property chain check in `check_axiom_two_element`.
        let chain: Vec<OPE> = (0..POLL_STEP * 2)
            .map(|i| OPE::Property(ObjectProperty::new(format!("http://ex.org/r{i}"))))
            .collect();
        let chain_ax = K::SubObjectPropertyOf(
            SubObjectPropertyExpression::Chain(chain),
            OPE::Property(ObjectProperty::new("http://ex.org/sup")),
        );
        let mut ops = 0usize;
        assert!(matches!(
            check_axiom_two_element(&chain_ax, &mut ops, &cancelled),
            Err(Error::Cancelled)
        ));

        // 2. `SimplifiedTargets::build` polls cancellation.
        let meter = Meter::new(None);
        let mut dag = TargetDag::new(&meter, &Limits::default()).expect("dag");
        for i in 0..POLL_STEP * 2 {
            dag.intern_node(
                TargetKey::CoreClass(i as u32),
                0,
                &meter,
                &Limits::default(),
            )
            .expect("intern");
        }
        let sig_classes = vec![true; POLL_STEP * 2];
        let sig_roles: FxHashSet<&str> = FxHashSet::default();
        assert!(matches!(
            SimplifiedTargets::build(&dag, &sig_classes, &sig_roles, &meter, &cancelled),
            Err(Error::Cancelled)
        ));

        // 3. Checked taxonomy hierarchy walks poll cancellation.
        let ofn = "Prefix(:=<http://ex.org/>) Ontology(SubClassOf(:A :B) SubClassOf(:B :C))";
        let doc = ofn_read::parse(ofn).unwrap();
        let rows: Vec<&K> = doc.axioms.iter().map(|a| &a.kind).collect();
        let out = Saturation::new()
            .classify(&rows, None, &base_limits(1))
            .unwrap();
        let a_node = out
            .taxonomy
            .node_of(&Class::new("http://ex.org/A"))
            .unwrap();
        let c_node = out
            .taxonomy
            .node_of(&Class::new("http://ex.org/C"))
            .unwrap();
        assert!(matches!(
            walk_ancestors_checked(&out.taxonomy, a_node, &meter, &cancelled),
            Err(Error::Cancelled)
        ));
        assert!(matches!(
            walk_descendants_checked(&out.taxonomy, c_node, &meter, &cancelled),
            Err(Error::Cancelled)
        ));
    }

    #[test]
    fn r3_p2a_synthesized_bottom_properties_mark_empty_true() {
        // Case 1: core has no top/bottom properties; synthesizing missing bottom properties
        // must set `empty == true` while non-bottom detached properties keep `empty == false`.
        let ofn_plain = r#"
Prefix(:=<http://ex.org/>)
Ontology(
  SubClassOf(:A :B)
)
"#;
        let doc = ofn_read::parse(ofn_plain).unwrap();
        let rows: Vec<&K> = doc.axioms.iter().map(|a| &a.kind).collect();
        let mut sat = Saturation::new();
        let _ = sat.classify(&rows, None, &base_limits(1)).unwrap();

        let extra_obj = vec![
            ObjectProperty::new(vocab::OWL_BOTTOM_OBJECT_PROPERTY),
            ObjectProperty::new("http://ex.org/p_detached"),
        ];
        let extra_data = vec![
            DataProperty::new(vocab::OWL_BOTTOM_DATA_PROPERTY),
            DataProperty::new("http://ex.org/d_detached"),
        ];
        let meter = Meter::new(None);
        let snap = RoleHierarchySnapshot::capture(
            &sat,
            &extra_obj,
            &extra_data,
            &meter,
            &Limits::default(),
        )
        .expect("capture without top properties");

        let mut obj_map = FxHashMap::default();
        snap.visit(true, &mut |p, empty, _sups| {
            obj_map.insert(p.to_owned(), empty);
            true
        });
        assert_eq!(
            obj_map.get(vocab::OWL_BOTTOM_OBJECT_PROPERTY),
            Some(&true),
            "synthesized owl:bottomObjectProperty must have empty == true"
        );
        assert_eq!(
            obj_map.get("http://ex.org/p_detached"),
            Some(&false),
            "ordinary detached object property must have empty == false"
        );

        let mut data_map = FxHashMap::default();
        snap.visit(false, &mut |p, empty, _sups| {
            data_map.insert(p.to_owned(), empty);
            true
        });
        assert_eq!(
            data_map.get(vocab::OWL_BOTTOM_DATA_PROPERTY),
            Some(&true),
            "synthesized owl:bottomDataProperty must have empty == true"
        );
        assert_eq!(
            data_map.get("http://ex.org/d_detached"),
            Some(&false),
            "ordinary detached data property must have empty == false"
        );

        // Case 2: core includes owl:topObjectProperty and owl:topDataProperty (non-empty);
        // synthesizing missing bottom properties must still set `empty == true` even when
        // inheriting superproperties from the top-property row.
        let ofn_with_top = r#"
Prefix(:=<http://ex.org/>)
Prefix(owl:=<http://www.w3.org/2002/07/owl#>)
Ontology(
  SubObjectPropertyOf(:r owl:topObjectProperty)
  SubDataPropertyOf(:d owl:topDataProperty)
  SubClassOf(:A :B)
)
"#;
        let doc2 = ofn_read::parse(ofn_with_top).unwrap();
        let rows2: Vec<&K> = doc2.axioms.iter().map(|a| &a.kind).collect();
        let mut sat2 = Saturation::new();
        let _ = sat2.classify(&rows2, None, &base_limits(1)).unwrap();

        let meter2 = Meter::new(None);
        let snap2 = RoleHierarchySnapshot::capture(
            &sat2,
            &extra_obj,
            &extra_data,
            &meter2,
            &Limits::default(),
        )
        .expect("capture with top properties");
        let mut obj_map2 = FxHashMap::default();
        snap2.visit(true, &mut |p, empty, _sups| {
            obj_map2.insert(p.to_owned(), empty);
            true
        });
        assert_eq!(
            obj_map2.get(vocab::OWL_BOTTOM_OBJECT_PROPERTY),
            Some(&true),
            "synthesized owl:bottomObjectProperty must have empty == true when topObjectProperty is present"
        );
        let mut data_map2 = FxHashMap::default();
        snap2.visit(false, &mut |p, empty, _sups| {
            data_map2.insert(p.to_owned(), empty);
            true
        });
        assert_eq!(
            data_map2.get(vocab::OWL_BOTTOM_DATA_PROPERTY),
            Some(&true),
            "synthesized owl:bottomDataProperty must have empty == true when topDataProperty is present"
        );
    }

    #[test]
    fn failed_component_preserves_paid_peak_for_fallback() {
        use std::sync::{Arc, Mutex};
        let mut body = String::from("Prefix(:=<urn:pool:>) Ontology(");
        for i in 0..300 {
            body.push_str(&format!("SubClassOf(:A{i} :B{i}) "));
        }
        body.push(')');
        let doc = ofn_read::parse(&body).unwrap();
        let rows: Vec<_> = doc.axioms.iter().map(|a| &a.kind).collect();
        let attempt = |cap: usize| {
            let grants = Arc::new(Mutex::new(Vec::<usize>::new()));
            let recorded = grants.clone();
            let limits = Limits {
                charge: Some(Arc::new(move |bytes| {
                    let mut calls = recorded.lock().unwrap();
                    if calls.iter().sum::<usize>().saturating_add(bytes) > cap {
                        return false;
                    }
                    calls.push(bytes);
                    true
                })),
                ..base_limits(1)
            };
            let admitted = Arc::default();
            let session = Session {
                limits: &limits,
                admitted: &admitted,
                peak: Default::default(),
                held: 0,
                defer: Default::default(),
            };
            let meter = Meter::new(None);
            let outcome = run_component(None, &rows, &[], &session, &meter, 0).unwrap();
            let calls = grants.lock().unwrap().clone();
            if cap == usize::MAX {
                assert!(matches!(outcome, ComponentOutcome::Complete(_)));
            } else {
                assert!(matches!(outcome, ComponentOutcome::Memory));
                assert!(calls.len() >= 2);
                let paid = calls.iter().sum::<usize>();
                assert_eq!(admitted.load(Ordering::Relaxed), paid);
                assert!(session.accept(paid));
                assert_eq!(*grants.lock().unwrap(), calls);
                assert!(session.accept(paid + 1));
                assert_eq!(&grants.lock().unwrap()[calls.len()..], &[1]);
            }
            calls
        };
        let mut grants = attempt(usize::MAX);
        assert!(grants.pop().unwrap() > 1);
        attempt(grants.iter().sum::<usize>() + 1);
    }

    #[test]
    fn r3_p1a_live_component_stays_charged_on_outer_meter_until_drop() {
        let ofn = r#"
Prefix(:=<http://ex.org/>)
Ontology(
  SubClassOf(:A :B)
  SubClassOf(:B :C)
)
"#;
        let doc = ofn_read::parse(ofn).unwrap();
        let rows: Vec<&K> = doc.axioms.iter().map(|a| &a.kind).collect();
        let limits = base_limits(1);
        let admitted = std::sync::Arc::new(AtomicUsize::new(0));
        let session = Session {
            limits: &limits,
            admitted: &admitted,
            peak: std::cell::Cell::new(0),
            held: 0,
            defer: std::cell::Cell::new(false),
        };
        let meter = Meter::new(None);

        let comp =
            match run_component(None, &rows, &[], &session, &meter, 0).expect("run_component") {
                ComponentOutcome::Complete(c) => c,
                _ => panic!("expected complete component"),
            };
        assert!(
            comp.guard.bytes() > 0,
            "completed component must charge non-zero retained bytes"
        );
        assert_eq!(
            meter.live(),
            comp.guard.bytes(),
            "outer meter must keep live component bytes charged while component is alive"
        );
        drop(comp);
        assert_eq!(
            meter.live(),
            0,
            "dropping LiveComponent must release its outer-meter charge"
        );
    }
}

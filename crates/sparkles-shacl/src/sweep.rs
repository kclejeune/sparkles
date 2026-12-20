//! Columnar predicate-sweeping and precomputed direct-`Id` constraint evaluation for
//! SHACL shapes with large focus sets (`focus.len() >= 256`).
//!
//! Instead of issuing per-focus random `SPO` seeks and allocating a `Vec<Id>` per
//! `(focus, property)`, simple predicate paths (`CPath::Pred(p)` and `^p`) sort focus IDs
//! once and sweep `PSO`/`POS` sequentially in disjoint parallel ranges using a single
//! reusable value buffer per worker. Core constraints (`sh:nodeKind`, `sh:datatype`,
//! numeric ranges, `sh:in`, `sh:class`, `sh:closed`) are pre-compiled once per shape and
//! evaluated on raw `Id` tags/inline values where possible.

use crate::memo::hash_bytes_for_len;
use crate::path::CPath;
use crate::report::ValidationResult;
use crate::shapes::{Constraint, NodeKind, ShapeId, Tid};
use crate::validate::{Cx, Engine, Out, RPath};
use anyhow::Result;
use oxrdf::vocab::xsd as xsd_iri;
use oxrdf::{Literal, NamedNode, Term};
use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};
use sparkles_core::id::{Id, Tag};
use sparkles_core::index::Perm;
use sparkles_core::sparql::value::{self, Value};
use sparkles_core::store::{Chunk, TermKind};
use sparkles_core::xsd;
use std::cmp::Ordering;
use std::sync::Arc;

/// Minimum focus-set cardinality to engage columnar predicate sweeping.
pub(crate) const SWEEP_MIN_FOCUS: usize = 256;

/// Target number of focus nodes per parallel sweep partition.
const PAR_SWEEP_CHUNK: usize = 4_096;

/// Default aggregate byte upper bound across all pre-materialized `sh:class` instance
/// sets prepared for a single shape (8 MiB).
const DEFAULT_CLASS_CACHE_BYTES: usize = 8 << 20;

/// Explicit memory budgets below this threshold skip `sh:class` instance-set caching.
const MIN_CLASS_CACHE_BUDGET: u64 = 256 * 1024;

#[cfg(test)]
type FinalFlushHook = Option<Box<dyn FnMut()>>;
#[cfg(test)]
type ValuePollHook = Option<Box<dyn FnMut(usize)>>;

#[cfg(test)]
thread_local! {
    static SWEEP_FINAL_FLUSH_HOOK: std::cell::RefCell<FinalFlushHook> =
        const { std::cell::RefCell::new(None) };
    static SWEEP_VALUE_POLL_HOOK: std::cell::RefCell<ValuePollHook> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(crate) fn set_sweep_test_hooks(final_flush: FinalFlushHook, value_poll: ValuePollHook) {
    SWEEP_FINAL_FLUSH_HOOK.with(|h| *h.borrow_mut() = final_flush);
    SWEEP_VALUE_POLL_HOOK.with(|h| *h.borrow_mut() = value_poll);
}

/// If `path` simplifies to a single forward or inverse predicate, return `(predicate_id,
/// is_inverse)`.
pub(crate) fn simple_pred(path: &CPath) -> Option<(Id, bool)> {
    let mut inv = false;
    let mut cur = path;
    loop {
        match cur {
            CPath::Pred(p) => return Some((*p, inv)),
            CPath::Inverse(inner) => {
                inv = !inv;
                cur = inner;
            }
            _ => return None,
        }
    }
}

#[inline]
fn is_stored(id: Id) -> bool {
    !matches!(id.tag(), Tag::Local | Tag::Undef)
}

fn msg(s: String) -> Vec<Literal> {
    vec![Literal::new_simple_literal(s)]
}

pub(crate) enum PreparedClass {
    /// Pre-materialized set of all SHACL instances of `class` (including subclasses),
    /// shared across identical `sh:class` constraints in the same shape.
    Instances(Arc<FxHashSet<Id>>),
    /// Subclass closure (`class` + all `rdfs:subClassOf*` subclasses), checked via
    /// zero-allocation `SPO` scan on `rdf:type`.
    Subclasses(Arc<FxHashSet<Id>>),
}

#[derive(Clone, Copy)]
pub(crate) enum FastDatatype {
    Boolean,
    Integer,
    Double,
    Decimal,
    DateTime,
    Date,
    Other,
}

impl FastDatatype {
    fn of(dt: &NamedNode) -> Self {
        let s = dt.as_str();
        if s == xsd_iri::BOOLEAN.as_str() {
            Self::Boolean
        } else if s == xsd_iri::INTEGER.as_str() {
            Self::Integer
        } else if s == xsd_iri::DOUBLE.as_str() {
            Self::Double
        } else if s == xsd_iri::DECIMAL.as_str() {
            Self::Decimal
        } else if s == xsd_iri::DATE_TIME.as_str() {
            Self::DateTime
        } else if s == xsd_iri::DATE.as_str() {
            Self::Date
        } else {
            Self::Other
        }
    }

    #[inline]
    fn matches(self, engine: &Engine<'_>, dt: &NamedNode, v: Id) -> Result<bool> {
        match v.tag() {
            Tag::Bool => Ok(matches!(self, Self::Boolean)),
            Tag::Int => Ok(matches!(self, Self::Integer)),
            Tag::Double => Ok(matches!(self, Self::Double)),
            Tag::Decimal => Ok(matches!(self, Self::Decimal)),
            Tag::DateTime => Ok(matches!(self, Self::DateTime)),
            Tag::Date => Ok(matches!(self, Self::Date)),
            Tag::BNode => Ok(false),
            Tag::Undef | Tag::Special => anyhow::bail!("cannot decode id {v:?}"),
            Tag::Vocab | Tag::Delta => {
                match engine.data.snap.term_kind(v) {
                    TermKind::Other => anyhow::bail!("cannot decode id {v:?}"),
                    TermKind::Literal => {}
                    _ => return Ok(false),
                }
                Ok(match engine.term(v)? {
                    Term::Literal(l) => l.datatype() == dt.as_ref() && xsd::is_valid(&l),
                    _ => false,
                })
            }
            Tag::Local => Ok(match engine.term(v)? {
                Term::Literal(l) => l.datatype() == dt.as_ref() && xsd::is_valid(&l),
                _ => false,
            }),
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum RangeKind {
    MinExclusive,
    MinInclusive,
    MaxExclusive,
    MaxInclusive,
}

impl RangeKind {
    #[inline]
    fn name(self) -> &'static str {
        match self {
            Self::MinExclusive => "MinExclusive",
            Self::MinInclusive => "MinInclusive",
            Self::MaxExclusive => "MaxExclusive",
            Self::MaxInclusive => "MaxInclusive",
        }
    }

    #[inline]
    fn accept(self, ord: Ordering) -> bool {
        match self {
            Self::MinExclusive => ord == Ordering::Greater,
            Self::MinInclusive => ord != Ordering::Less,
            Self::MaxExclusive => ord == Ordering::Less,
            Self::MaxInclusive => ord != Ordering::Greater,
        }
    }
}

/// Pre-compiled constraint representation avoiding repeated per-focus allocations and
/// enabling direct `Id` tag / inline-value / O(1) class checks.
pub(crate) enum PreparedConstraint<'s> {
    Class {
        cls_tid: Tid,
        checker: PreparedClass,
        component: NamedNode,
    },
    Datatype {
        dt: &'s NamedNode,
        fast: FastDatatype,
        component: NamedNode,
    },
    NodeKind {
        kind: NodeKind,
        component: NamedNode,
    },
    MinCount {
        min: u64,
        component: NamedNode,
    },
    MaxCount {
        max: u64,
        component: NamedNode,
    },
    Range {
        kind: RangeKind,
        term: &'s Term,
        bound: &'s Value,
        fast_i64: Option<i64>,
        component: NamedNode,
    },
    HasValue {
        tid: Tid,
        want: Id,
        component: NamedNode,
    },
    In {
        tids: &'s [Tid],
        allowed: Vec<Id>,
        component: NamedNode,
    },
    Closed {
        allowed_orig: Vec<Id>,
        allowed_sorted: Vec<Id>,
        component: NamedNode,
    },
    Generic(&'s Constraint),
}

impl PreparedConstraint<'_> {
    /// Whether this constraint can possibly fail when `values` is empty.
    #[inline]
    pub(crate) fn empty_sensitive(&self) -> bool {
        match self {
            Self::MinCount { min, .. } => *min > 0,
            Self::HasValue { .. } => true,
            Self::Generic(c) => {
                matches!(
                    c,
                    Constraint::Equals(_) | Constraint::Sparql(_) | Constraint::Component(_)
                ) || matches!(c, Constraint::QualifiedMin(q) if q.min.unwrap_or(0) > 0)
            }
            _ => false,
        }
    }
}

/// Heap allocation size of `ArcInner<FxHashSet<Id>>` (strong/weak atomic counts plus the
/// `FxHashSet<Id>` header, excluding its hashbrown bucket buffer).
const ARC_SET_ALLOC_BYTES: usize = {
    let raw = 2 * std::mem::size_of::<usize>() + std::mem::size_of::<FxHashSet<Id>>();
    let align = if std::mem::align_of::<FxHashSet<Id>>() > std::mem::align_of::<usize>() {
        std::mem::align_of::<FxHashSet<Id>>()
    } else {
        std::mem::align_of::<usize>()
    };
    (raw + align - 1) & !(align - 1)
};

#[inline]
const fn class_set_retained_bytes(len_or_cap: usize) -> usize {
    ARC_SET_ALLOC_BYTES + hash_bytes_for_len::<Id>(len_or_cap)
}

impl<'a> Engine<'a> {
    pub(crate) fn class_instance_budget_bytes(&self) -> usize {
        let mem = self
            .query_memory
            .into_iter()
            .chain(self.query_limits.as_ref().and_then(|q| q.max_memory_bytes))
            .min();
        match mem {
            Some(m) if m < MIN_CLASS_CACHE_BUDGET => 0,
            Some(m) => ((m / 16) as usize).min(DEFAULT_CLASS_CACHE_BYTES),
            None => DEFAULT_CLASS_CACHE_BYTES,
        }
    }

    pub(crate) fn prepare_constraints(
        &self,
        si: ShapeId,
        indices: &[usize],
        focus_len: usize,
    ) -> Result<Vec<PreparedConstraint<'a>>> {
        let shape = &self.shapes.shapes[si];
        let mut out = Vec::with_capacity(indices.len());
        let mut remaining_class_bytes = self.class_instance_budget_bytes();
        let mut cached_classes: FxHashMap<Id, Arc<FxHashSet<Id>>> = FxHashMap::default();
        let mut cached_map_bytes = 0usize;
        let check = || self.check_data_scan();

        for &idx in indices {
            self.check_limits()?;
            let c = &shape.constraints[idx];
            let component = c.component();
            let p = match c {
                Constraint::Class(cls) => {
                    let cid = self.id(*cls);
                    let checker = if let Some(existing) = cached_classes.get(&cid) {
                        PreparedClass::Instances(Arc::clone(existing))
                    } else {
                        let subs = self.data.subclasses_checked(cid, check)?;
                        let next_map_bytes = hash_bytes_for_len::<(Id, Arc<FxHashSet<Id>>)>(
                            cached_classes.len() + 1,
                        );
                        // When hashbrown grows `cached_classes`, the new bucket buffer
                        // (`next_map_bytes`) overlaps with the old buffer (`cached_map_bytes`,
                        // already deducted from `remaining_class_bytes`) until `insert` frees
                        // the old buffer. Require headroom for the full replacement buffer
                        // during growth, then retain only the steady-state delta afterwards.
                        let map_peak_needed = if next_map_bytes > cached_map_bytes {
                            next_map_bytes
                        } else {
                            0
                        };
                        let map_retained_delta = next_map_bytes.saturating_sub(cached_map_bytes);
                        if remaining_class_bytes
                            >= ARC_SET_ALLOC_BYTES.saturating_add(map_peak_needed)
                            && is_stored(self.data.rdf_type)
                        {
                            let mut est = 0u64;
                            let max_est = (focus_len as u64).saturating_mul(8).max(65_536);
                            let mut fits = true;
                            for &sub in subs.iter() {
                                if is_stored(sub) {
                                    est = est.saturating_add(
                                        self.data
                                            .snap
                                            .count(Perm::Pos, &[self.data.rdf_type.0, sub.0])?,
                                    );
                                    if est > max_est
                                        || class_set_retained_bytes(est as usize)
                                            .saturating_add(map_peak_needed)
                                            > remaining_class_bytes
                                    {
                                        fits = false;
                                        break;
                                    }
                                }
                            }
                            if fits {
                                let instances = self.data.instances_checked(cid, check)?;
                                let est_peak = class_set_retained_bytes(instances.len())
                                    .saturating_add(map_peak_needed);
                                if est_peak <= remaining_class_bytes {
                                    let set: Arc<FxHashSet<Id>> =
                                        Arc::new(instances.into_iter().collect());
                                    let actual_set_bytes = class_set_retained_bytes(set.capacity());
                                    let actual_peak =
                                        actual_set_bytes.saturating_add(map_peak_needed);
                                    if actual_peak <= remaining_class_bytes {
                                        cached_classes.insert(cid, Arc::clone(&set));
                                        remaining_class_bytes -=
                                            actual_set_bytes + map_retained_delta;
                                        cached_map_bytes = next_map_bytes;
                                        PreparedClass::Instances(set)
                                    } else {
                                        PreparedClass::Subclasses(subs)
                                    }
                                } else {
                                    PreparedClass::Subclasses(subs)
                                }
                            } else {
                                PreparedClass::Subclasses(subs)
                            }
                        } else {
                            PreparedClass::Subclasses(subs)
                        }
                    };
                    PreparedConstraint::Class {
                        cls_tid: *cls,
                        checker,
                        component,
                    }
                }
                Constraint::Datatype(dt) => PreparedConstraint::Datatype {
                    dt,
                    fast: FastDatatype::of(dt),
                    component,
                },
                Constraint::NodeKind(kind) => PreparedConstraint::NodeKind {
                    kind: *kind,
                    component,
                },
                Constraint::MinCount(min) => PreparedConstraint::MinCount {
                    min: *min,
                    component,
                },
                Constraint::MaxCount(max) => PreparedConstraint::MaxCount {
                    max: *max,
                    component,
                },
                Constraint::MinExclusive(t, v)
                | Constraint::MinInclusive(t, v)
                | Constraint::MaxExclusive(t, v)
                | Constraint::MaxInclusive(t, v) => {
                    let kind = match c {
                        Constraint::MinExclusive(..) => RangeKind::MinExclusive,
                        Constraint::MinInclusive(..) => RangeKind::MinInclusive,
                        Constraint::MaxExclusive(..) => RangeKind::MaxExclusive,
                        _ => RangeKind::MaxInclusive,
                    };
                    let fast_i64 = match v {
                        Value::Integer(n) => Some(i64::from(*n)),
                        _ => None,
                    };
                    PreparedConstraint::Range {
                        kind,
                        term: t,
                        bound: v,
                        fast_i64,
                        component,
                    }
                }
                Constraint::HasValue(tid) => PreparedConstraint::HasValue {
                    tid: *tid,
                    want: self.id(*tid),
                    component,
                },
                Constraint::In(tids) => {
                    let mut allowed: Vec<Id> = tids.iter().map(|t| self.id(*t)).collect();
                    allowed.sort_unstable();
                    allowed.dedup();
                    PreparedConstraint::In {
                        tids,
                        allowed,
                        component,
                    }
                }
                Constraint::Closed { allowed, .. } => {
                    let allowed_orig: Vec<Id> = allowed.iter().map(|t| self.id(*t)).collect();
                    let mut allowed_sorted = allowed_orig.clone();
                    allowed_sorted.sort_unstable();
                    allowed_sorted.dedup();
                    PreparedConstraint::Closed {
                        allowed_orig,
                        allowed_sorted,
                        component,
                    }
                }
                other => PreparedConstraint::Generic(other),
            };
            out.push(p);
        }
        Ok(out)
    }

    #[inline]
    fn eval_prepared_constraints(
        &self,
        si: ShapeId,
        focus: Id,
        values: &[Id],
        prepared: &[PreparedConstraint<'_>],
        out: &mut Out,
        cx: &mut Cx,
    ) -> Result<()> {
        let shape = &self.shapes.shapes[si];
        let path = || {
            if shape.path.is_some() {
                RPath::Shape
            } else {
                RPath::None
            }
        };

        for p in prepared {
            match p {
                PreparedConstraint::MinCount { min, component } => {
                    if (values.len() as u64) < *min {
                        self.report(
                            out,
                            si,
                            focus,
                            path(),
                            None,
                            component.clone(),
                            None,
                            || {
                                msg(format!(
                                    "minCount[{min}]: Invalid cardinality: expected min {min}: Got count = {}",
                                    values.len()
                                ))
                            },
                        )?;
                    }
                }
                PreparedConstraint::MaxCount { max, component } => {
                    if (values.len() as u64) > *max {
                        self.report(
                            out,
                            si,
                            focus,
                            path(),
                            None,
                            component.clone(),
                            None,
                            || {
                                msg(format!(
                                    "maxCount[{max}]: Invalid cardinality: expected max {max}: Got count = {}",
                                    values.len()
                                ))
                            },
                        )?;
                    }
                }
                PreparedConstraint::Class {
                    cls_tid,
                    checker,
                    component,
                } => {
                    for (idx, &v) in values.iter().enumerate() {
                        if idx.is_multiple_of(256) {
                            #[cfg(test)]
                            SWEEP_VALUE_POLL_HOOK.with(|h| {
                                if let Some(f) = h.borrow_mut().as_mut() {
                                    f(idx);
                                }
                            });
                            self.check_limits()?;
                        }
                        let ok = match checker {
                            PreparedClass::Instances(set) => set.contains(&v),
                            PreparedClass::Subclasses(subs) => {
                                if self.controls.active() {
                                    self.data
                                        .has_any_type_checked(v, subs, || self.check_data_scan())?
                                } else {
                                    self.data.has_any_type_checked(v, subs, || Ok(()))?
                                }
                            }
                        };
                        if !ok {
                            self.report(
                                out,
                                si,
                                focus,
                                path(),
                                Some(v),
                                component.clone(),
                                None,
                                || {
                                    msg(format!(
                                        "ClassConstraint[{}]: Expected class {} for {}",
                                        self.shapes.term(*cls_tid),
                                        self.shapes.term(*cls_tid),
                                        self.show(v)
                                    ))
                                },
                            )?;
                            if out.stop() {
                                return Ok(());
                            }
                        }
                    }
                }
                PreparedConstraint::Datatype {
                    dt,
                    fast,
                    component,
                } => {
                    for (idx, &v) in values.iter().enumerate() {
                        if idx.is_multiple_of(256) {
                            #[cfg(test)]
                            SWEEP_VALUE_POLL_HOOK.with(|h| {
                                if let Some(f) = h.borrow_mut().as_mut() {
                                    f(idx);
                                }
                            });
                            self.check_limits()?;
                        }
                        if !fast.matches(self, dt, v)? {
                            self.report(
                                out,
                                si,
                                focus,
                                path(),
                                Some(v),
                                component.clone(),
                                None,
                                || {
                                    msg(format!(
                                        "DatatypeConstraint[{dt}]: Expected {dt} : Actual {}",
                                        self.show(v)
                                    ))
                                },
                            )?;
                            if out.stop() {
                                return Ok(());
                            }
                        }
                    }
                }
                PreparedConstraint::NodeKind { kind, component } => {
                    for (idx, &v) in values.iter().enumerate() {
                        if idx.is_multiple_of(256) {
                            #[cfg(test)]
                            SWEEP_VALUE_POLL_HOOK.with(|h| {
                                if let Some(f) = h.borrow_mut().as_mut() {
                                    f(idx);
                                }
                            });
                            self.check_limits()?;
                        }
                        let ok = match self.data.snap.term_kind(v) {
                            TermKind::Iri => kind.matches(true, false, false),
                            TermKind::BNode => kind.matches(false, true, false),
                            TermKind::Literal => kind.matches(false, false, true),
                            TermKind::Triple => kind.matches(false, false, false),
                            TermKind::Other => {
                                let t = self.term(v)?;
                                kind.matches(
                                    matches!(t, Term::NamedNode(_)),
                                    matches!(t, Term::BlankNode(_)),
                                    matches!(t, Term::Literal(_)),
                                )
                            }
                        };
                        if !ok {
                            self.report(
                                out,
                                si,
                                focus,
                                path(),
                                Some(v),
                                component.clone(),
                                None,
                                || {
                                    msg(format!(
                                        "NodeKind[{}] Expected {} for {}",
                                        kind.iri(),
                                        kind.iri(),
                                        self.show(v)
                                    ))
                                },
                            )?;
                            if out.stop() {
                                return Ok(());
                            }
                        }
                    }
                }
                PreparedConstraint::Range {
                    kind,
                    term,
                    bound,
                    fast_i64,
                    component,
                } => {
                    for (idx, &v) in values.iter().enumerate() {
                        if idx.is_multiple_of(256) {
                            #[cfg(test)]
                            SWEEP_VALUE_POLL_HOOK.with(|h| {
                                if let Some(f) = h.borrow_mut().as_mut() {
                                    f(idx);
                                }
                            });
                            self.check_limits()?;
                        }
                        let ok = if v.tag() == Tag::Int
                            && let Some(b) = *fast_i64
                        {
                            kind.accept(v.as_i64().cmp(&b))
                        } else {
                            matches!(value::compare(&self.value(v)?, bound), Ok(Some(o)) if kind.accept(o))
                        };
                        if !ok {
                            self.report(
                                out,
                                si,
                                focus,
                                path(),
                                Some(v),
                                component.clone(),
                                None,
                                || {
                                    msg(format!(
                                        "{}[{term}]: value {} not in range",
                                        kind.name(),
                                        self.show(v)
                                    ))
                                },
                            )?;
                            if out.stop() {
                                return Ok(());
                            }
                        }
                    }
                }
                PreparedConstraint::HasValue {
                    tid,
                    want,
                    component,
                } => {
                    let mut found = false;
                    for (chunk_idx, chunk) in values.chunks(256).enumerate() {
                        #[cfg(test)]
                        SWEEP_VALUE_POLL_HOOK.with(|h| {
                            if let Some(f) = h.borrow_mut().as_mut() {
                                f(chunk_idx * 256);
                            }
                        });
                        let _ = chunk_idx;
                        self.check_limits()?;
                        if chunk.contains(want) {
                            found = true;
                            break;
                        }
                    }
                    if !found {
                        self.report(
                            out,
                            si,
                            focus,
                            path(),
                            None,
                            component.clone(),
                            None,
                            || msg(format!("HasValue[{}]", self.shapes.term(*tid))),
                        )?;
                    }
                }
                PreparedConstraint::In {
                    tids,
                    allowed,
                    component,
                } => {
                    let use_bsearch = allowed.len() > 16;
                    for (idx, &v) in values.iter().enumerate() {
                        if idx.is_multiple_of(256) {
                            #[cfg(test)]
                            SWEEP_VALUE_POLL_HOOK.with(|h| {
                                if let Some(f) = h.borrow_mut().as_mut() {
                                    f(idx);
                                }
                            });
                            self.check_limits()?;
                        }
                        let ok = if use_bsearch {
                            allowed.binary_search(&v).is_ok()
                        } else {
                            allowed.contains(&v)
                        };
                        if !ok {
                            self.report(
                                out,
                                si,
                                focus,
                                path(),
                                Some(v),
                                component.clone(),
                                None,
                                || {
                                    msg(format!(
                                        "InConstraint[{}] : Expected one of the list : {}",
                                        tids.iter()
                                            .map(|t| self.shapes.term(*t).to_string())
                                            .collect::<Vec<_>>()
                                            .join(", "),
                                        self.show(v)
                                    ))
                                },
                            )?;
                            if out.stop() {
                                return Ok(());
                            }
                        }
                    }
                }
                PreparedConstraint::Closed {
                    allowed_orig,
                    allowed_sorted,
                    component,
                } => {
                    let use_bsearch = allowed_sorted.len() > 16;
                    for (idx, &v) in values.iter().enumerate() {
                        if idx.is_multiple_of(256) {
                            #[cfg(test)]
                            SWEEP_VALUE_POLL_HOOK.with(|h| {
                                if let Some(f) = h.borrow_mut().as_mut() {
                                    f(idx);
                                }
                            });
                            self.check_limits()?;
                        }
                        let edges = if self.controls.active() {
                            self.data.out_edges_checked(v, || self.check_data_scan())?
                        } else {
                            self.data.out_edges(v)?
                        };
                        for (pred_id, obj_id) in edges {
                            let ok = if use_bsearch {
                                allowed_sorted.binary_search(&pred_id).is_ok()
                            } else {
                                allowed_sorted.contains(&pred_id)
                            };
                            if !ok {
                                self.report(
                                    out,
                                    si,
                                    focus,
                                    RPath::Pred(pred_id),
                                    Some(obj_id),
                                    component.clone(),
                                    None,
                                    || {
                                        msg(format!(
                                            "Closed[{}] Property {} : Object {}",
                                            allowed_orig
                                                .iter()
                                                .map(|a| self.show(*a))
                                                .collect::<Vec<_>>()
                                                .join(" "),
                                            self.show(pred_id),
                                            self.show(obj_id)
                                        ))
                                    },
                                )?;
                                if out.stop() {
                                    return Ok(());
                                }
                            }
                        }
                    }
                }
                PreparedConstraint::Generic(c) => {
                    self.check(si, c, focus, values, out, cx)?;
                }
            }
            if out.stop() {
                return Ok(());
            }
        }
        Ok(())
    }

    /// Evaluate pre-compiled node-shape constraints (`values = &[focus]`) over a sorted focus
    /// slice, parallelizing large focus sets across rayon chunks.
    pub(crate) fn sweep_node_constraints(
        &self,
        si: ShapeId,
        sorted_focus: &[Id],
        prepared: &[PreparedConstraint<'_>],
        stack_frames: &[ShapeId],
        results: &mut Vec<ValidationResult>,
    ) -> Result<()> {
        let run_chunk = |chunk: &[Id]| -> Result<Vec<ValidationResult>> {
            let mut out = Out::collect();
            let mut cx = Cx::default();
            for (i, &f) in chunk.iter().enumerate() {
                if i.is_multiple_of(256) {
                    self.check_limits()?;
                }
                for &frame in stack_frames {
                    cx.push_frame(frame, f);
                }
                let r = self.eval_prepared_constraints(si, f, &[f], prepared, &mut out, &mut cx);
                for _ in 0..stack_frames.len() {
                    cx.pop_frame();
                }
                r?;
            }
            self.check_limits()?;
            Ok(out.results)
        };
        if self.parallel && sorted_focus.len() >= 512 {
            let par = || -> Vec<Result<Vec<ValidationResult>>> {
                sorted_focus.par_chunks(1024).map(run_chunk).collect()
            };
            let parts = match &self.pool {
                Some(pool) => pool.install(par),
                None => par(),
            };
            for part in parts {
                results.extend(part?);
            }
        } else {
            results.extend(run_chunk(sorted_focus)?);
        }
        self.check_limits()?;
        Ok(())
    }

    /// Evaluate pre-compiled constraints on a complex property path (`Seq`, `Alt`,
    /// `ZeroOrMore`, `OneOrMore`, `ZeroOrOne`, or inverse compound paths) streaming per
    /// focus node while reusing bounded suffix and transitive-closure cache entries.
    pub(crate) fn sweep_complex_property(
        &self,
        si: ShapeId,
        sorted_focus: &[Id],
        prepared: &[PreparedConstraint<'_>],
        stack_frames: &[ShapeId],
        results: &mut Vec<ValidationResult>,
    ) -> Result<()> {
        if sorted_focus.is_empty() || prepared.is_empty() {
            return Ok(());
        }
        let has_empty_sensitive = prepared.iter().any(PreparedConstraint::empty_sensitive);
        let run_chunk = |chunk: &[Id]| -> Result<Vec<ValidationResult>> {
            let mut out = Out::collect();
            let mut cx = Cx::default();
            for (i, &f) in chunk.iter().enumerate() {
                if i.is_multiple_of(256) {
                    self.check_limits()?;
                }
                let values = self.value_nodes_cached(si, f)?;
                if values.is_empty() && !has_empty_sensitive {
                    continue;
                }
                for &frame in stack_frames {
                    cx.push_frame(frame, f);
                }
                let r = self.eval_prepared_constraints(
                    si,
                    f,
                    values.as_slice(),
                    prepared,
                    &mut out,
                    &mut cx,
                );
                for _ in 0..stack_frames.len() {
                    cx.pop_frame();
                }
                r?;
            }
            self.check_limits()?;
            Ok(out.results)
        };
        if self.parallel && sorted_focus.len() >= 512 {
            let par = || -> Vec<Result<Vec<ValidationResult>>> {
                sorted_focus.par_chunks(1024).map(run_chunk).collect()
            };
            let parts = match &self.pool {
                Some(pool) => pool.install(par),
                None => par(),
            };
            for part in parts {
                results.extend(part?);
            }
        } else {
            results.extend(run_chunk(sorted_focus)?);
        }
        self.check_limits()?;
        Ok(())
    }

    /// Evaluate pre-compiled constraints on a simple property path (`CPath::Pred(p)` or
    /// `^p`) by sweeping `PSO`/`POS` in sorted order across disjoint parallel focus ranges.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn sweep_simple_property(
        &self,
        si: ShapeId,
        pred: Id,
        inverse: bool,
        sorted_focus: &[Id],
        prepared: &[PreparedConstraint<'_>],
        stack_frames: &[ShapeId],
        results: &mut Vec<ValidationResult>,
    ) -> Result<()> {
        if sorted_focus.is_empty() || prepared.is_empty() {
            return Ok(());
        }
        let has_empty_sensitive = prepared.iter().any(PreparedConstraint::empty_sensitive);
        let perm = if inverse { Perm::Pos } else { Perm::Pso };
        let pred_count = if is_stored(pred) {
            self.data.snap.count(perm, &[pred.0])?
        } else {
            0
        };

        // Fast exit when the predicate has zero triples in the store.
        if pred_count == 0 {
            if !has_empty_sensitive {
                self.check_limits()?;
                return Ok(());
            }
            let run_empty = |chunk: &[Id]| -> Result<Vec<ValidationResult>> {
                let mut out = Out::collect();
                let mut cx = Cx::default();
                for (i, &f) in chunk.iter().enumerate() {
                    if i.is_multiple_of(256) {
                        self.check_limits()?;
                    }
                    for &frame in stack_frames {
                        cx.push_frame(frame, f);
                    }
                    let r = self.eval_prepared_constraints(si, f, &[], prepared, &mut out, &mut cx);
                    for _ in 0..stack_frames.len() {
                        cx.pop_frame();
                    }
                    r?;
                }
                self.check_limits()?;
                Ok(out.results)
            };
            if self.parallel && sorted_focus.len() >= 512 {
                let par = || -> Vec<Result<Vec<ValidationResult>>> {
                    sorted_focus.par_chunks(1024).map(run_empty).collect()
                };
                let parts = match &self.pool {
                    Some(pool) => pool.install(par),
                    None => par(),
                };
                for part in parts {
                    results.extend(part?);
                }
            } else {
                results.extend(run_empty(sorted_focus)?);
            }
            self.check_limits()?;
            return Ok(());
        }

        // Use sequential PSO/POS sweep when the predicate is dense enough relative to the
        // focus set; for extremely sparse focus sets inside a massive predicate, use
        // zero-allocation reused-buffer seeks with the same pre-compiled constraints.
        let use_pso_sweep = pred_count <= (sorted_focus.len() as u64).saturating_mul(64);

        let run_chunk = |chunk: &[Id]| -> Result<Vec<ValidationResult>> {
            let mut out = Out::collect();
            let mut cx = Cx::default();
            if use_pso_sweep {
                self.sweep_pso_chunk(perm, pred, chunk, has_empty_sensitive, |f, vals| {
                    for &frame in stack_frames {
                        cx.push_frame(frame, f);
                    }
                    let r =
                        self.eval_prepared_constraints(si, f, vals, prepared, &mut out, &mut cx);
                    for _ in 0..stack_frames.len() {
                        cx.pop_frame();
                    }
                    r
                })?;
            } else {
                let mut vals = Vec::new();
                let check = || self.check_data_scan();
                for (i, &f) in chunk.iter().enumerate() {
                    if i.is_multiple_of(256) {
                        self.check_limits()?;
                    }
                    if inverse {
                        self.data.collect_subjects_into(pred, f, &mut vals, check)?;
                    } else {
                        self.data.collect_objects_into(f, pred, &mut vals, check)?;
                    }
                    if vals.is_empty() && !has_empty_sensitive {
                        continue;
                    }
                    for &frame in stack_frames {
                        cx.push_frame(frame, f);
                    }
                    let r =
                        self.eval_prepared_constraints(si, f, &vals, prepared, &mut out, &mut cx);
                    for _ in 0..stack_frames.len() {
                        cx.pop_frame();
                    }
                    r?;
                }
                self.check_limits()?;
            }
            Ok(out.results)
        };

        if self.parallel && sorted_focus.len() >= 512 {
            let par = || -> Vec<Result<Vec<ValidationResult>>> {
                sorted_focus
                    .par_chunks(PAR_SWEEP_CHUNK)
                    .map(run_chunk)
                    .collect()
            };
            let parts = match &self.pool {
                Some(pool) => pool.install(par),
                None => par(),
            };
            for part in parts {
                results.extend(part?);
            }
        } else {
            results.extend(run_chunk(sorted_focus)?);
        }
        self.check_limits()?;
        Ok(())
    }

    /// Stream `(focus, value)` pairs for a simple property path into `on_pair` via a sorted
    /// `PSO`/`POS` sweep (used by batched ASK validators to avoid per-focus `SPO` seeks).
    pub(crate) fn sweep_simple_property_pairs(
        &self,
        pred: Id,
        inverse: bool,
        sorted_focus: &[Id],
        mut on_pair: impl FnMut(Id, Id) -> Result<()>,
    ) -> Result<()> {
        if sorted_focus.is_empty() || !is_stored(pred) {
            return Ok(());
        }
        let perm = if inverse { Perm::Pos } else { Perm::Pso };
        let pred_count = self.data.snap.count(perm, &[pred.0])?;
        if pred_count == 0 {
            return Ok(());
        }
        if pred_count <= (sorted_focus.len() as u64).saturating_mul(64) {
            self.sweep_pso_chunk(perm, pred, sorted_focus, false, |f, vals| {
                for &v in vals {
                    on_pair(f, v)?;
                }
                Ok(())
            })
        } else {
            let mut vals = Vec::new();
            let check = || self.check_data_scan();
            for (i, &f) in sorted_focus.iter().enumerate() {
                if i.is_multiple_of(256) {
                    self.check_limits()?;
                }
                if inverse {
                    self.data.collect_subjects_into(pred, f, &mut vals, check)?;
                } else {
                    self.data.collect_objects_into(f, pred, &mut vals, check)?;
                }
                for &v in &vals {
                    on_pair(f, v)?;
                }
            }
            Ok(())
        }
    }

    /// Core sequential `PSO`/`POS` merge-sweep over a sorted focus slice `chunk`.
    /// Calls `on_focus(f, vals)` with each focus node's distinct sorted value slice,
    /// reusing a single scratch `Vec<Id>` across the entire chunk.
    fn sweep_pso_chunk(
        &self,
        perm: Perm,
        pred: Id,
        chunk: &[Id],
        call_on_empty: bool,
        mut on_focus: impl FnMut(Id, &[Id]) -> Result<()>,
    ) -> Result<()> {
        if chunk.is_empty() {
            return Ok(());
        }
        let lo = [pred.0, chunk[0].0, 0, 0];
        let hi = [pred.0, chunk[chunk.len() - 1].0, u64::MAX, u64::MAX];
        let sel = &self.data.sel;
        let check = || self.check_data_scan();

        let mut fi: usize = 0;
        let mut vals: Vec<Id> = Vec::new();
        let mut last_val: Option<Id> = None;
        let mut callback_err: Option<anyhow::Error> = None;

        // Flush `chunk[fi]` (which currently owns `vals`), then advance `fi` past any
        // focus nodes strictly less than `next_key`, calling `on_focus(f, &[])` when needed.
        let flush_until = |fi: &mut usize,
                           vals: &mut Vec<Id>,
                           last_val: &mut Option<Id>,
                           next_key: u64,
                           on_focus: &mut dyn FnMut(Id, &[Id]) -> Result<()>|
         -> Result<()> {
            if *fi < chunk.len() && chunk[*fi].0 < next_key {
                if !vals.is_empty() || call_on_empty {
                    on_focus(chunk[*fi], vals)?;
                }
                vals.clear();
                *last_val = None;
                *fi += 1;
            }
            if call_on_empty {
                while *fi < chunk.len() && chunk[*fi].0 < next_key {
                    if (*fi).is_multiple_of(256) {
                        self.check_limits()?;
                    }
                    on_focus(chunk[*fi], &[])?;
                    *fi += 1;
                }
            } else if *fi < chunk.len() && chunk[*fi].0 < next_key {
                let rel = chunk[*fi..].partition_point(|id| id.0 < next_key);
                *fi += rel;
            }
            Ok(())
        };

        self.data
            .snap
            .scan_between_checked(perm, lo, hi, check, |c| {
                if fi >= chunk.len() {
                    return Ok(false);
                }
                match c {
                    Chunk::Block(b, s, e) => {
                        let focus_col = &b.cols[1][s..e];
                        if focus_col.is_empty() {
                            return Ok(true);
                        }
                        // Block-level skip when entire block precedes the current focus node.
                        if focus_col[focus_col.len() - 1] < chunk[fi].0 {
                            check()?;
                            return Ok(true);
                        }
                        let val_col = &b.cols[2][s..e];
                        let graph_col = &b.cols[3][s..e];
                        let mut i = if focus_col[0] < chunk[fi].0 {
                            focus_col.partition_point(|&x| x < chunk[fi].0)
                        } else {
                            0
                        };
                        while i < focus_col.len() {
                            if i.is_multiple_of(256) {
                                check()?;
                            }
                            let f_raw = focus_col[i];
                            let target = chunk[fi].0;
                            if f_raw > target {
                                if let Err(err) = flush_until(
                                    &mut fi,
                                    &mut vals,
                                    &mut last_val,
                                    f_raw,
                                    &mut on_focus,
                                ) {
                                    callback_err = Some(err);
                                    return Ok(false);
                                }
                                if fi >= chunk.len() {
                                    return Ok(false);
                                }
                                let next_target = chunk[fi].0;
                                if f_raw < next_target {
                                    let rel = focus_col[i..].partition_point(|&x| x < next_target);
                                    i += rel;
                                    continue;
                                }
                            }
                            // Tight sequential run over all rows matching `chunk[fi]`.
                            let cur = chunk[fi].0;
                            while i < focus_col.len() && focus_col[i] == cur {
                                if i.is_multiple_of(256) {
                                    check()?;
                                }
                                if sel.accepts(graph_col[i]) {
                                    let v = Id(val_col[i]);
                                    if last_val != Some(v) {
                                        last_val = Some(v);
                                        vals.push(v);
                                    }
                                }
                                i += 1;
                            }
                        }
                    }
                    Chunk::Row(k) => {
                        let f_raw = k[1];
                        let target = chunk[fi].0;
                        if f_raw < target {
                            return Ok(true);
                        }
                        if f_raw > target {
                            if let Err(err) =
                                flush_until(&mut fi, &mut vals, &mut last_val, f_raw, &mut on_focus)
                            {
                                callback_err = Some(err);
                                return Ok(false);
                            }
                            if fi >= chunk.len() || f_raw != chunk[fi].0 {
                                return Ok(fi < chunk.len());
                            }
                        }
                        if sel.accepts(k[3]) {
                            let v = Id(k[2]);
                            if last_val != Some(v) {
                                last_val = Some(v);
                                vals.push(v);
                            }
                        }
                    }
                }
                Ok(fi < chunk.len())
            })?;

        if let Some(err) = callback_err {
            return Err(err);
        }

        // Flush the final active focus node and any trailing unmatched focus nodes.
        if fi < chunk.len() {
            if !vals.is_empty() || call_on_empty {
                on_focus(chunk[fi], &vals)?;
                #[cfg(test)]
                SWEEP_FINAL_FLUSH_HOOK.with(|h| {
                    if let Some(f) = h.borrow_mut().as_mut() {
                        f();
                    }
                });
            }
            fi += 1;
        }
        if call_on_empty {
            while fi < chunk.len() {
                if fi.is_multiple_of(256) {
                    self.check_limits()?;
                }
                on_focus(chunk[fi], &[])?;
                fi += 1;
            }
        }
        self.check_limits()?;
        Ok(())
    }
}

#[cfg(test)]
pub(crate) fn prepared_class_bytes(prepared: &[PreparedConstraint<'_>]) -> usize {
    let mut seen: FxHashSet<usize> = FxHashSet::default();
    let mut total = 0usize;
    for p in prepared {
        if let PreparedConstraint::Class {
            checker: PreparedClass::Instances(set),
            ..
        } = p
        {
            let ptr = Arc::as_ptr(set) as usize;
            if seen.insert(ptr) {
                total += class_set_retained_bytes(set.capacity());
            }
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::DataGraph;
    use crate::shapes::Shapes;
    use crate::validate::ValidateOptions;
    use crate::vocab::SH_NS;
    use sparkles_core::io::{RdfFormat, Source};
    use sparkles_core::store::{Store, StoreOptions};
    use std::fmt::Write;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct HookGuard;
    impl Drop for HookGuard {
        fn drop(&mut self) {
            set_sweep_test_hooks(None, None);
        }
    }

    #[test]
    fn aggregate_class_instance_budget_caps_total_bytes_across_many_constraints() {
        let store = Store::in_memory(StoreOptions::default());
        let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
        for i in 0..500 {
            writeln!(ttl, "ex:x{i} a ex:Target ; ex:v ex:inst{} .", i % 200).unwrap();
        }
        for c in 0..80 {
            for j in 0..200 {
                writeln!(ttl, "ex:inst{j} a ex:C{c} .").unwrap();
            }
        }
        store
            .load(&[Source::from_bytes(
                ttl.into_bytes(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let snap = store.snapshot();

        let mut shape_ttl = format!(
            "@prefix sh: <{SH_NS}> .\n@prefix ex: <http://ex.org/> .\n\
             ex:S a sh:NodeShape ; sh:targetClass ex:Target ; sh:property [\n  sh:path ex:v ;\n"
        );
        for c in 0..80 {
            writeln!(shape_ttl, "  sh:class ex:C{c} ;").unwrap();
        }
        shape_ttl.push_str("] .\n");
        let shapes = Shapes::parse(&shape_ttl, RdfFormat::Turtle, None).unwrap();

        let opts = ValidateOptions {
            parallel: false,
            query_memory: Some(256 * 1024),
            ..Default::default()
        };
        let (dg, ids) = DataGraph::new(snap.clone(), None, &[], &[], &shapes).unwrap();
        let engine = Engine::new(&shapes, &dg, ids, &opts).unwrap();
        let prop_si = shapes
            .shapes
            .iter()
            .position(|s| s.path.is_some())
            .expect("property shape");
        let indices: Vec<usize> = (0..shapes.shapes[prop_si].constraints.len()).collect();
        let prepared = engine.prepare_constraints(prop_si, &indices, 500).unwrap();
        let used = prepared_class_bytes(&prepared);
        let budget = engine.class_instance_budget_bytes();
        assert!(
            used <= budget,
            "aggregate prepared sh:class bytes {used} exceeded budget {budget}"
        );
        // With 80 classes of 200 instances each (~2304 B each), only a subset should be
        // materialized while the rest fall back cleanly to subclass scans.
        let materialized = prepared
            .iter()
            .filter(|p| {
                matches!(
                    p,
                    PreparedConstraint::Class {
                        checker: PreparedClass::Instances(_),
                        ..
                    }
                )
            })
            .count();
        assert!(materialized > 0 && materialized < 80);

        let report = crate::validate(&snap, &shapes, &opts).unwrap();
        assert!(report.conforms);
    }

    #[test]
    fn aggregate_class_instance_budget_caps_many_singleton_classes_including_arc_and_map() {
        let store = Store::in_memory(StoreOptions::default());
        let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
        for i in 0..256 {
            writeln!(ttl, "ex:x{i} a ex:Target ; ex:v ex:only .").unwrap();
        }
        for c in 0..300 {
            writeln!(ttl, "ex:only a ex:C{c} .").unwrap();
        }
        store
            .load(&[Source::from_bytes(
                ttl.into_bytes(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let snap = store.snapshot();

        let mut shape_ttl = format!(
            "@prefix sh: <{SH_NS}> .\n@prefix ex: <http://ex.org/> .\n\
             ex:S a sh:NodeShape ; sh:targetClass ex:Target ; sh:property [\n  sh:path ex:v ;\n"
        );
        for c in 0..300 {
            writeln!(shape_ttl, "  sh:class ex:C{c} ;").unwrap();
        }
        shape_ttl.push_str("] .\n");
        let shapes = Shapes::parse(&shape_ttl, RdfFormat::Turtle, None).unwrap();

        let opts = ValidateOptions {
            parallel: false,
            query_memory: Some(256 * 1024),
            ..Default::default()
        };
        let (dg, ids) = DataGraph::new(snap.clone(), None, &[], &[], &shapes).unwrap();
        let engine = Engine::new(&shapes, &dg, ids, &opts).unwrap();
        let prop_si = shapes
            .shapes
            .iter()
            .position(|s| s.path.is_some())
            .expect("property shape");
        let indices: Vec<usize> = (0..shapes.shapes[prop_si].constraints.len()).collect();
        let prepared = engine.prepare_constraints(prop_si, &indices, 256).unwrap();
        let budget = engine.class_instance_budget_bytes();
        let materialized = prepared
            .iter()
            .filter(|p| {
                matches!(
                    p,
                    PreparedConstraint::Class {
                        checker: PreparedClass::Instances(_),
                        ..
                    }
                )
            })
            .count();
        let retained_sets = prepared_class_bytes(&prepared);
        let aux_map = hash_bytes_for_len::<(Id, Arc<FxHashSet<Id>>)>(materialized);
        assert!(
            retained_sets + aux_map <= budget,
            "retained Arc+set bytes ({retained_sets}) + cached_classes map ({aux_map}) exceeded budget {budget}"
        );
        // Verify peak memory across every map-resize boundary (including old + new buffer
        // overlap during hashbrown grow) stays strictly within budget.
        let one_singleton_bytes = prepared_class_bytes(&prepared[..1]);
        let mut peak_with_overlap = 0usize;
        for n in 1..=materialized {
            let prev_map = hash_bytes_for_len::<(Id, Arc<FxHashSet<Id>>)>(n - 1);
            let next_map = hash_bytes_for_len::<(Id, Arc<FxHashSet<Id>>)>(n);
            let map_peak = if next_map > prev_map {
                prev_map + next_map
            } else {
                next_map
            };
            let live_peak = n * one_singleton_bytes + map_peak;
            peak_with_overlap = peak_with_overlap.max(live_peak);
            assert!(
                live_peak <= budget,
                "insertion {n} resize overlap peak ({live_peak}) exceeded budget {budget}"
            );
        }
        // Confirm the next insertion past `materialized` would have exceeded the budget
        // (e.g. the 128 -> 256 bucket resize boundary at insertion 113).
        let next_n = materialized + 1;
        let prev_map = hash_bytes_for_len::<(Id, Arc<FxHashSet<Id>>)>(materialized);
        let next_map = hash_bytes_for_len::<(Id, Arc<FxHashSet<Id>>)>(next_n);
        let next_peak = next_n * one_singleton_bytes
            + if next_map > prev_map {
                prev_map + next_map
            } else {
                next_map
            };
        assert!(
            next_peak > budget,
            "expected insertion {next_n} peak ({next_peak}) to exceed budget {budget}"
        );
        assert!(
            materialized > 0 && materialized <= 112,
            "expected resize-bounded singleton materialization (<= 112), got {materialized}"
        );

        let report = crate::validate(&snap, &shapes, &opts).unwrap();
        assert!(report.conforms);
    }

    #[test]
    fn prepared_sweep_observes_cancellation_inside_value_loop_and_after_final_callback() {
        let store = Store::in_memory(StoreOptions::default());
        let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
        for i in 0..256 {
            writeln!(ttl, "ex:x{i:03} a ex:Target ; ex:v 1 .").unwrap();
        }
        // Give the last focus 16,000 valid integer values so direct-Id value loops run
        // well past multiple 256-value polling boundaries.
        for j in 2..16_002 {
            writeln!(ttl, "ex:x255 ex:v {j} .").unwrap();
        }
        store
            .load(&[Source::from_bytes(
                ttl.into_bytes(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let snap = store.snapshot();

        let shapes = Shapes::parse(
            &format!(
                "@prefix sh: <{SH_NS}> .
                 @prefix ex: <http://ex.org/> .
                 @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
                 ex:S a sh:NodeShape ;
                     sh:targetClass ex:Target ;
                     sh:property [
                         sh:path ex:v ;
                         sh:datatype xsd:integer ;
                         sh:minInclusive 0 ;
                     ] ."
            ),
            RdfFormat::Turtle,
            None,
        )
        .unwrap();

        // 1. Cancel mid-way through a 16,000-value direct-Id loop (at idx == 1024).
        {
            let _guard = HookGuard;
            let cancel = Arc::new(AtomicBool::new(false));
            let c_hook = Arc::clone(&cancel);
            set_sweep_test_hooks(
                None,
                Some(Box::new(move |idx| {
                    if idx >= 1024 {
                        c_hook.store(true, Ordering::Relaxed);
                    }
                })),
            );
            let err = crate::validate(
                &snap,
                &shapes,
                &ValidateOptions {
                    parallel: false,
                    cancel: Some(cancel),
                    ..Default::default()
                },
            )
            .expect_err("cancellation inside direct-Id value loop must fail");
            assert!(
                matches!(
                    err.downcast_ref::<sparkles_core::Error>(),
                    Some(sparkles_core::Error::Cancelled)
                ),
                "expected Cancelled, got {err:#}"
            );
        }

        // 2. Cancel right at the final focus callback boundary after all values complete.
        {
            let _guard = HookGuard;
            let cancel = Arc::new(AtomicBool::new(false));
            let c_hook = Arc::clone(&cancel);
            set_sweep_test_hooks(
                Some(Box::new(move || {
                    c_hook.store(true, Ordering::Relaxed);
                })),
                None,
            );
            let err = crate::validate(
                &snap,
                &shapes,
                &ValidateOptions {
                    parallel: false,
                    cancel: Some(cancel),
                    ..Default::default()
                },
            )
            .expect_err("cancellation at final sweep callback boundary must fail");
            assert!(
                matches!(
                    err.downcast_ref::<sparkles_core::Error>(),
                    Some(sparkles_core::Error::Cancelled)
                ),
                "expected Cancelled, got {err:#}"
            );
        }
    }
}

#[test]
fn datatype_sweep_refuses_missing_vocabulary_slots() {
    let store = sparkles_core::store::Store::in_memory(Default::default());
    let shapes = crate::Shapes::default();
    let (data, ids) =
        crate::data::DataGraph::new(store.snapshot(), None, &[], &[], &shapes).unwrap();
    let engine = Engine::new(&shapes, &data, ids, &Default::default()).unwrap();
    for bad in [
        Id::new(sparkles_core::id::Tag::Vocab, 999),
        Id::delta(999),
        Id::UNDEF,
    ] {
        assert!(
            FastDatatype::Integer
                .matches(&engine, &xsd_iri::INTEGER.into_owned(), bad)
                .is_err()
        );
    }
}

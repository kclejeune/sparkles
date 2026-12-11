//! Spanning-forest equality merges for OWL 2 RL equality-generating rules
//! (`prp-fp`, `prp-ifp`, `cls-maxc2`, `cls-maxqc3`, `cls-maxqc4`, `prp-key`).
//!
//! Ordinary join evaluation of these rules emits `O(k^2)` ordered `owl:sameAs` pairs for
//! every `k`-member equivalence bucket sharing a functional subject, inverse-functional
//! value, max-cardinality-1 restriction, or `owl:hasKey` tuple. When `owl:sameAs` is
//! closed under symmetry and transitivity (either via [`crate::equiv::EquivTable`] or
//! via `eq-sym` + `eq-trans` in the rule set), emitting a grounded spanning tree of
//! `k - 1` edges `(y_0, owl:sameAs, y_i)` per bucket derives the exact same equivalence
//! closure in `O(k)` work and `O(k)` memory.
//!
//! Every emitted edge `(u, owl:sameAs, v)` satisfies the original rule body on the
//! current graph snapshot, every omitted pair `(y_i, y_j)` is connected by a path of
//! emitted edges within the bucket, all working buffers are pre-admitted against
//! [`Budget`]/[`Held`], cancellation/deadlines are polled inside every scan, and work
//! ordering is deterministic across thread counts.

use super::{Atom, CBuiltin, CHead, CRule, Limits, Slot, incremental_blocker};
use crate::budget::{Budget, BudgetFailure, Held, table_bytes, table_grown};
use crate::builtins::{BuiltinKind, same_value};
use crate::facts::Memo;
use crate::graph::{Graph, Triple};
use crate::terms::{Kind, Terms};
use oxrdf::Term;
use oxrdf::vocab::{rdf, rdfs};
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use std::mem::size_of;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

const OWL_SAME_AS: &str = "http://www.w3.org/2002/07/owl#sameAs";
const OWL_FUNCTIONAL_PROPERTY: &str = "http://www.w3.org/2002/07/owl#FunctionalProperty";
const OWL_INVERSE_FUNCTIONAL_PROPERTY: &str =
    "http://www.w3.org/2002/07/owl#InverseFunctionalProperty";
const OWL_MAX_CARDINALITY: &str = "http://www.w3.org/2002/07/owl#maxCardinality";
const OWL_MAX_QUALIFIED_CARDINALITY: &str = "http://www.w3.org/2002/07/owl#maxQualifiedCardinality";
const OWL_ON_PROPERTY: &str = "http://www.w3.org/2002/07/owl#onProperty";
const OWL_ON_CLASS: &str = "http://www.w3.org/2002/07/owl#onClass";
const OWL_THING: &str = "http://www.w3.org/2002/07/owl#Thing";
const OWL_HAS_KEY: &str = "http://www.w3.org/2002/07/owl#hasKey";

/// Maximum number of distinct simple paths enumerated for a single branching `owl:hasKey`
/// list before giving up on deduplicating further branches. Normal RDF lists have 1 path.
const MAX_KEY_LIST_PATHS: usize = 256;

/// Vocabulary term IDs used by spanning-forest equality rule detection and evaluation.
#[derive(Clone, Copy, Debug)]
struct Vocab {
    same_as: u64,
    rdf_type: u64,
    rdf_first: u64,
    rdf_rest: u64,
    rdf_nil: u64,
    owl_fp: u64,
    owl_ifp: u64,
    owl_max_card: u64,
    owl_max_qcard: u64,
    owl_on_property: u64,
    owl_on_class: u64,
    owl_thing: u64,
    owl_has_key: u64,
    /// Unused except to keep imports clean if needed later.
    _rdfs_sub_class_of: u64,
}

impl Vocab {
    fn new(terms: &Terms) -> Result<Self, BudgetFailure> {
        let iri = |s: &str| terms.id_for(&Term::NamedNode(oxrdf::NamedNode::new_unchecked(s)));
        Ok(Self {
            same_as: iri(OWL_SAME_AS)?,
            rdf_type: terms.id_for(&Term::NamedNode(rdf::TYPE.into_owned()))?,
            rdf_first: terms.rdf_first,
            rdf_rest: terms.rdf_rest,
            rdf_nil: terms.rdf_nil,
            owl_fp: iri(OWL_FUNCTIONAL_PROPERTY)?,
            owl_ifp: iri(OWL_INVERSE_FUNCTIONAL_PROPERTY)?,
            owl_max_card: iri(OWL_MAX_CARDINALITY)?,
            owl_max_qcard: iri(OWL_MAX_QUALIFIED_CARDINALITY)?,
            owl_on_property: iri(OWL_ON_PROPERTY)?,
            owl_on_class: iri(OWL_ON_CLASS)?,
            owl_thing: iri(OWL_THING)?,
            owl_has_key: iri(OWL_HAS_KEY)?,
            _rdfs_sub_class_of: terms.id_for(&Term::NamedNode(rdfs::SUB_CLASS_OF.into_owned()))?,
        })
    }
}

#[derive(Clone, Copy, Debug)]
struct SimpleRule {
    ri: usize,
    not_literal: bool,
}

#[derive(Clone, Copy, Debug)]
struct MaxCardRule {
    ri: usize,
    one_const: u64,
    not_literal: bool,
}

#[derive(Clone, Copy, Debug)]
struct MultiKeyRules {
    ri_first: usize,
    ri_next: usize,
    ri_key: usize,
    key_agree_pred: u64,
}

/// Detected spanning-forest equality merge plan for a compiled rule set.
#[derive(Debug)]
pub(crate) struct SpanningEqualityPlan {
    vocab: Vocab,
    prp_fp: Vec<SimpleRule>,
    prp_ifp: Vec<SimpleRule>,
    cls_maxc2: Vec<MaxCardRule>,
    cls_maxqc3: Vec<MaxCardRule>,
    cls_maxqc4: Vec<MaxCardRule>,
    prp_key_1: Vec<SimpleRule>,
    prp_key_2: Vec<SimpleRule>,
    /// Multi-property (`>= 3`) `prp-key` replacement (active only when `same_as_compression`
    /// is active so warm-cache incremental DRed never lacks `keyAgree` rows).
    prp_key_multi: Option<MultiKeyRules>,
    /// When `start.is_some()` (incremental update), if `keyAgree` has zero rows in
    /// `0..start` while an `owl:hasKey` exists, refresh `ri_first` once so warm-cache
    /// incremental updates after an empty-`EquivTable` compressed run remain sound.
    key_agree_refresh: Option<(usize, u64)>,
    replaced: FxHashSet<usize>,
}

impl SpanningEqualityPlan {
    /// Detect admitted equality-generating rules in `rules`.
    ///
    /// Returns `Ok(None)` when `rules` do not guarantee `owl:sameAs` symmetry +
    /// transitivity, are not monotone, or contain no admitted equality rules.
    pub(crate) fn detect(
        rules: &[CRule],
        terms: &Terms,
        same_as_compressed: bool,
        has_start: bool,
    ) -> Result<Option<Self>, BudgetFailure> {
        // Only activate for monotone programs where derivation order cannot change the
        // least fixpoint (same admissibility criterion as `closure::Closures`).
        if rules
            .iter()
            .any(|r| incremental_blocker(r, terms).is_some())
        {
            return Ok(None);
        }
        if !crate::closure::Closures::admits(rules, terms)? {
            return Ok(None);
        }
        let vocab = Vocab::new(terms)?;
        if !same_as_compressed && !has_same_as_sym_and_trans(rules, vocab.same_as) {
            return Ok(None);
        }

        let mut prp_fp = Vec::new();
        let mut prp_ifp = Vec::new();
        let mut cls_maxc2 = Vec::new();
        let mut cls_maxqc3 = Vec::new();
        let mut cls_maxqc4 = Vec::new();
        let mut prp_key_1 = Vec::new();
        let mut prp_key_2 = Vec::new();
        let mut replaced = FxHashSet::default();

        for (ri, r) in rules.iter().enumerate() {
            if let Some(not_literal) = match_prp_fp(r, &vocab) {
                prp_fp.push(SimpleRule { ri, not_literal });
                replaced.insert(ri);
            } else if let Some(not_literal) = match_prp_ifp(r, &vocab) {
                prp_ifp.push(SimpleRule { ri, not_literal });
                replaced.insert(ri);
            } else if let Some((one_const, not_literal)) = match_cls_maxc2(r, &vocab) {
                cls_maxc2.push(MaxCardRule {
                    ri,
                    one_const,
                    not_literal,
                });
                replaced.insert(ri);
            } else if let Some((one_const, not_literal)) = match_cls_maxqc3(r, &vocab) {
                cls_maxqc3.push(MaxCardRule {
                    ri,
                    one_const,
                    not_literal,
                });
                replaced.insert(ri);
            } else if let Some((one_const, not_literal)) = match_cls_maxqc4(r, &vocab) {
                cls_maxqc4.push(MaxCardRule {
                    ri,
                    one_const,
                    not_literal,
                });
                replaced.insert(ri);
            } else if let Some(not_literal) = match_prp_key_1(r, &vocab) {
                prp_key_1.push(SimpleRule { ri, not_literal });
                replaced.insert(ri);
            } else if let Some(not_literal) = match_prp_key_2(r, &vocab) {
                prp_key_2.push(SimpleRule { ri, not_literal });
                replaced.insert(ri);
            }
        }

        let multi = if !prp_key_1.is_empty() && !prp_key_2.is_empty() {
            match_prp_key_multi(rules, &vocab)
        } else {
            None
        };
        let (prp_key_multi, key_agree_refresh) = match multi {
            Some(m) if same_as_compressed && !has_start => {
                replaced.insert(m.ri_first);
                replaced.insert(m.ri_next);
                replaced.insert(m.ri_key);
                (Some(m), None)
            }
            Some(m) if has_start => (None, Some((m.ri_first, m.key_agree_pred))),
            _ => (None, None),
        };

        if replaced.is_empty() && key_agree_refresh.is_none() {
            return Ok(None);
        }

        Ok(Some(Self {
            vocab,
            prp_fp,
            prp_ifp,
            cls_maxc2,
            cls_maxqc3,
            cls_maxqc4,
            prp_key_1,
            prp_key_2,
            prp_key_multi,
            key_agree_refresh,
            replaced,
        }))
    }

    #[inline]
    pub(crate) fn replaces(&self, ri: usize) -> bool {
        self.replaced.contains(&ri)
    }

    /// If an incremental update (`start.is_some()`) starts on a warm cache produced by a
    /// compressed run that had zero `owl:sameAs` merges (so `keyAgree` was skipped and not
    /// rebuilt), return `prp-key-first`'s rule index so it refreshes once.
    pub(crate) fn incremental_key_agree_refresh(&self, g: &Graph, start: u32) -> Option<usize> {
        let (ri_first, key_agree_pred) = self.key_agree_refresh?;
        if g.count_p(self.vocab.owl_has_key, 0, g.len()) > 0
            && g.count_p(key_agree_pred, 0, start) == 0
        {
            Some(ri_first)
        } else {
            None
        }
    }

    /// Plan the deterministic list of parallel [`EqWork`] items for iteration `[ds, de)`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn plan_iteration(
        &self,
        g: &Graph,
        terms: &Terms,
        naive: bool,
        ds: u32,
        de: u32,
        limits: &Limits,
    ) -> anyhow::Result<(Vec<EqWork>, Held)> {
        let mut work = Vec::new();
        let mut held = Held::new(&limits.budget);
        let mut scratch = Held::new(&limits.budget);
        let mut poll = Poll::new(None, limits.cancel.as_deref(), limits.deadline);
        poll.check()?;

        // 1. prp-fp
        if !self.prp_fp.is_empty() && g.count_p(self.vocab.rdf_type, 0, de) > 0 {
            let props = collect_typed_props(
                g,
                self.vocab.rdf_type,
                self.vocab.owl_fp,
                naive,
                ds,
                de,
                &mut scratch,
                &mut poll,
            )?;
            for rule in &self.prp_fp {
                for &(p, is_new) in &props {
                    if !is_new && g.count_p(p, ds, de) == 0 {
                        continue;
                    }
                    push_charged(
                        &mut work,
                        &mut held,
                        EqWork {
                            ri: rule.ri,
                            same_as: self.vocab.same_as,
                            ds,
                            de,
                            kind: EqWorkKind::Functional {
                                prop: p,
                                not_literal: rule.not_literal,
                                full: is_new,
                            },
                        },
                    )?;
                }
            }
        }

        // 2. prp-ifp
        if !self.prp_ifp.is_empty() && g.count_p(self.vocab.rdf_type, 0, de) > 0 {
            let props = collect_typed_props(
                g,
                self.vocab.rdf_type,
                self.vocab.owl_ifp,
                naive,
                ds,
                de,
                &mut scratch,
                &mut poll,
            )?;
            for rule in &self.prp_ifp {
                for &(p, is_new) in &props {
                    if !is_new && g.count_p(p, ds, de) == 0 {
                        continue;
                    }
                    push_charged(
                        &mut work,
                        &mut held,
                        EqWork {
                            ri: rule.ri,
                            same_as: self.vocab.same_as,
                            ds,
                            de,
                            kind: EqWorkKind::InverseFunctional {
                                prop: p,
                                not_literal: rule.not_literal,
                                full: is_new,
                            },
                        },
                    )?;
                }
            }
        }

        // 3. cls-maxc2
        if !self.cls_maxc2.is_empty() && g.count_p(self.vocab.owl_max_card, 0, de) > 0 {
            let schema_delta = naive
                || g.count_p(self.vocab.owl_max_card, ds, de) > 0
                || g.count_p(self.vocab.owl_on_property, ds, de) > 0;
            let type_delta = naive || g.count_p(self.vocab.rdf_type, ds, de) > 0;
            for rule in &self.cls_maxc2 {
                let groups = collect_max_card_groups(
                    g,
                    terms,
                    self.vocab.owl_max_card,
                    self.vocab.owl_on_property,
                    None,
                    rule.one_const,
                    de,
                    &mut scratch,
                    &mut poll,
                )?;
                for (prop, restrictions) in groups {
                    if !schema_delta && !type_delta && g.count_p(prop, ds, de) == 0 {
                        continue;
                    }
                    let extra = restrictions.capacity() * size_of::<u64>();
                    held.try_grow(extra)?;
                    push_charged(
                        &mut work,
                        &mut held,
                        EqWork {
                            ri: rule.ri,
                            same_as: self.vocab.same_as,
                            ds,
                            de,
                            kind: EqWorkKind::MaxCard {
                                rdf_type: self.vocab.rdf_type,
                                prop,
                                restrictions,
                                qual_class: None,
                                not_literal: rule.not_literal,
                                full: schema_delta,
                            },
                        },
                    )?;
                }
            }
        }

        // 4. cls-maxqc4
        if !self.cls_maxqc4.is_empty() && g.count_p(self.vocab.owl_max_qcard, 0, de) > 0 {
            let schema_delta = naive
                || g.count_p(self.vocab.owl_max_qcard, ds, de) > 0
                || g.count_p(self.vocab.owl_on_property, ds, de) > 0
                || g.count_p(self.vocab.owl_on_class, ds, de) > 0;
            let type_delta = naive || g.count_p(self.vocab.rdf_type, ds, de) > 0;
            for rule in &self.cls_maxqc4 {
                let groups = collect_max_card_groups(
                    g,
                    terms,
                    self.vocab.owl_max_qcard,
                    self.vocab.owl_on_property,
                    Some((self.vocab.owl_on_class, self.vocab.owl_thing)),
                    rule.one_const,
                    de,
                    &mut scratch,
                    &mut poll,
                )?;
                for (prop, restrictions) in groups {
                    if !schema_delta && !type_delta && g.count_p(prop, ds, de) == 0 {
                        continue;
                    }
                    let extra = restrictions.capacity() * size_of::<u64>();
                    held.try_grow(extra)?;
                    push_charged(
                        &mut work,
                        &mut held,
                        EqWork {
                            ri: rule.ri,
                            same_as: self.vocab.same_as,
                            ds,
                            de,
                            kind: EqWorkKind::MaxCard {
                                rdf_type: self.vocab.rdf_type,
                                prop,
                                restrictions,
                                qual_class: None,
                                not_literal: rule.not_literal,
                                full: schema_delta,
                            },
                        },
                    )?;
                }
            }
        }

        // 5. cls-maxqc3
        if !self.cls_maxqc3.is_empty() && g.count_p(self.vocab.owl_max_qcard, 0, de) > 0 {
            let schema_delta = naive
                || g.count_p(self.vocab.owl_max_qcard, ds, de) > 0
                || g.count_p(self.vocab.owl_on_property, ds, de) > 0
                || g.count_p(self.vocab.owl_on_class, ds, de) > 0;
            let type_delta = naive || g.count_p(self.vocab.rdf_type, ds, de) > 0;
            for rule in &self.cls_maxqc3 {
                let groups = collect_max_qcard_groups(
                    g,
                    terms,
                    self.vocab.owl_max_qcard,
                    self.vocab.owl_on_property,
                    self.vocab.owl_on_class,
                    rule.one_const,
                    de,
                    &mut scratch,
                    &mut poll,
                )?;
                for ((prop, qual_class), restrictions) in groups {
                    if !schema_delta && !type_delta && g.count_p(prop, ds, de) == 0 {
                        continue;
                    }
                    let extra = restrictions.capacity() * size_of::<u64>();
                    held.try_grow(extra)?;
                    push_charged(
                        &mut work,
                        &mut held,
                        EqWork {
                            ri: rule.ri,
                            same_as: self.vocab.same_as,
                            ds,
                            de,
                            kind: EqWorkKind::MaxCard {
                                rdf_type: self.vocab.rdf_type,
                                prop,
                                restrictions,
                                qual_class: Some(qual_class),
                                not_literal: rule.not_literal,
                                full: schema_delta,
                            },
                        },
                    )?;
                }
            }
        }

        // 6. prp-key (1, 2, and 3+ properties)
        let has_key_rules = !self.prp_key_1.is_empty()
            || !self.prp_key_2.is_empty()
            || self.prp_key_multi.is_some();
        if has_key_rules && g.count_p(self.vocab.owl_has_key, 0, de) > 0 {
            let schema_delta = naive
                || g.count_p(self.vocab.owl_has_key, ds, de) > 0
                || g.count_p(self.vocab.rdf_first, ds, de) > 0
                || g.count_p(self.vocab.rdf_rest, ds, de) > 0;
            let type_delta = naive || g.count_p(self.vocab.rdf_type, ds, de) > 0;
            let keys = collect_has_key_schemas(
                g,
                &self.vocab,
                !self.prp_key_1.is_empty(),
                !self.prp_key_2.is_empty(),
                self.prp_key_multi.is_some(),
                de,
                &mut scratch,
                &mut poll,
            )?;
            for (class, props, orig_len) in keys {
                if props.iter().any(|&p| g.count_p(p, 0, de) == 0) {
                    continue;
                }
                let any_prop_delta = props.iter().any(|&p| g.count_p(p, ds, de) > 0);
                if !schema_delta && !type_delta && !any_prop_delta {
                    continue;
                }
                let mut emit_key = |ri: usize, not_literal: bool| -> Result<(), BudgetFailure> {
                    let extra = if props.spilled() {
                        props.capacity() * size_of::<u64>()
                    } else {
                        0
                    };
                    if extra > 0 {
                        held.try_grow(extra)?;
                    }
                    push_charged(
                        &mut work,
                        &mut held,
                        EqWork {
                            ri,
                            same_as: self.vocab.same_as,
                            ds,
                            de,
                            kind: EqWorkKind::HasKey {
                                rdf_type: self.vocab.rdf_type,
                                class,
                                props: props.clone(),
                                not_literal,
                                full: schema_delta,
                            },
                        },
                    )
                };
                match orig_len {
                    1 => {
                        for rule in &self.prp_key_1 {
                            emit_key(rule.ri, rule.not_literal)?;
                        }
                    }
                    2 => {
                        for rule in &self.prp_key_2 {
                            emit_key(rule.ri, rule.not_literal)?;
                        }
                    }
                    _ => {
                        if let Some(m) = self.prp_key_multi {
                            emit_key(m.ri_key, false)?;
                        }
                    }
                }
            }
        }

        drop(scratch);
        Ok((work, held))
    }
}

/// One deterministic parallel work unit for spanning-forest equality merges.
pub(crate) struct EqWork {
    pub(crate) ri: usize,
    same_as: u64,
    ds: u32,
    de: u32,
    kind: EqWorkKind,
}

enum EqWorkKind {
    Functional {
        prop: u64,
        not_literal: bool,
        full: bool,
    },
    InverseFunctional {
        prop: u64,
        not_literal: bool,
        full: bool,
    },
    MaxCard {
        rdf_type: u64,
        prop: u64,
        restrictions: Vec<u64>,
        qual_class: Option<u64>,
        not_literal: bool,
        full: bool,
    },
    HasKey {
        rdf_type: u64,
        class: u64,
        props: SmallVec<[u64; 4]>,
        not_literal: bool,
        full: bool,
    },
}

impl EqWork {
    /// Execute this spanning-forest equality work item, returning `(out, out_held, err)`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn execute(
        &self,
        g: &Graph,
        terms: &Terms,
        rule_name: &str,
        abort: &AtomicBool,
        cancel: Option<&AtomicBool>,
        deadline: Option<Instant>,
        max_out: usize,
        budget: &Arc<Budget>,
    ) -> (Vec<Triple>, Held, Option<anyhow::Error>) {
        let mut out_held = Held::new(budget);
        let mut work_held = Held::new(budget);
        let mut out = Vec::new();
        let mut seen: FxHashSet<[u64; 2]> = FxHashSet::default();
        let mut poll = Poll::new(Some(abort), cancel, deadline);
        let res = {
            let mut emitter = Emitter {
                g,
                terms,
                same_as: self.same_as,
                max_out,
                out: &mut out,
                out_held: &mut out_held,
                seen: &mut seen,
                work_held: &mut work_held,
            };
            match &self.kind {
                EqWorkKind::Functional {
                    prop,
                    not_literal,
                    full,
                } => eval_functional(
                    g,
                    terms,
                    *prop,
                    *not_literal,
                    *full,
                    self.ds,
                    self.de,
                    &mut emitter,
                    &mut poll,
                ),
                EqWorkKind::InverseFunctional {
                    prop,
                    not_literal,
                    full,
                } => eval_inverse_functional(
                    g,
                    terms,
                    *prop,
                    *not_literal,
                    *full,
                    self.ds,
                    self.de,
                    &mut emitter,
                    &mut poll,
                ),
                EqWorkKind::MaxCard {
                    rdf_type,
                    prop,
                    restrictions,
                    qual_class,
                    not_literal,
                    full,
                } => eval_max_card(
                    g,
                    terms,
                    *rdf_type,
                    *prop,
                    restrictions,
                    *qual_class,
                    *not_literal,
                    *full,
                    self.ds,
                    self.de,
                    &mut emitter,
                    &mut poll,
                ),
                EqWorkKind::HasKey {
                    rdf_type,
                    class,
                    props,
                    not_literal,
                    full,
                } => eval_has_key(
                    g,
                    terms,
                    *rdf_type,
                    *class,
                    props,
                    *not_literal,
                    *full,
                    self.ds,
                    self.de,
                    &mut emitter,
                    &mut poll,
                ),
            }
        };
        drop(seen);
        drop(work_held);
        match res {
            Ok(()) => (out, out_held, None),
            Err(e) if e.is::<Stopped>() => {
                drop(out);
                drop(out_held);
                (Vec::new(), Held::new(budget), None)
            }
            Err(e) => {
                let err = match BudgetFailure::from_anyhow(&e) {
                    Some(m) => m.with_context(format!(" (rule '{rule_name}')")).into(),
                    None => e,
                };
                abort.store(true, Ordering::Relaxed);
                drop(out);
                drop(out_held);
                (Vec::new(), Held::new(budget), Some(err))
            }
        }
    }
}

// ====================================================== poll & charged helpers ===

/// Internal marker error used to unwind nested scans promptly when cancellation,
/// deadline, or sibling-worker abort is observed.
#[derive(Debug)]
struct Stopped;

impl std::fmt::Display for Stopped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("reasoning stopped")
    }
}

impl std::error::Error for Stopped {}

struct Poll<'a> {
    abort: Option<&'a AtomicBool>,
    cancel: Option<&'a AtomicBool>,
    deadline: Option<Instant>,
    ticks: u32,
}

impl<'a> Poll<'a> {
    fn new(
        abort: Option<&'a AtomicBool>,
        cancel: Option<&'a AtomicBool>,
        deadline: Option<Instant>,
    ) -> Self {
        Self {
            abort,
            cancel,
            deadline,
            ticks: 0,
        }
    }

    #[inline(always)]
    fn tick(&mut self) -> anyhow::Result<()> {
        self.ticks = self.ticks.wrapping_add(1);
        if self.ticks & 0x3FF == 0 {
            return self.check();
        }
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn check(&self) -> anyhow::Result<()> {
        if self.cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            if let Some(a) = self.abort {
                a.store(true, Ordering::Relaxed);
                return Err(Stopped.into());
            }
            anyhow::bail!("reasoning cancelled");
        }
        if self.deadline.is_some_and(|d| Instant::now() >= d) {
            if let Some(a) = self.abort {
                a.store(true, Ordering::Relaxed);
                return Err(Stopped.into());
            }
            anyhow::bail!("reasoning passed its deadline");
        }
        if self.abort.is_some_and(|a| a.load(Ordering::Relaxed)) {
            return Err(Stopped.into());
        }
        Ok(())
    }
}

/// Ensures `memo.scans` is accounted back to `g.base()` on drop.
struct BaseMemo<'a> {
    g: &'a Graph,
    memo: Memo,
}

impl<'a> BaseMemo<'a> {
    fn new(g: &'a Graph) -> Self {
        Self {
            g,
            memo: Memo::default(),
        }
    }
}

impl Drop for BaseMemo<'_> {
    fn drop(&mut self) {
        if let Some(b) = self.g.base() {
            b.add_scans(self.memo.scans);
        }
    }
}

fn push_charged<T>(v: &mut Vec<T>, held: &mut Held, val: T) -> Result<(), BudgetFailure> {
    if v.len() == v.capacity() {
        let old = v.capacity();
        let next = (old * 2).max(16);
        held.try_grow(next * size_of::<T>())?;
        v.reserve_exact(next - v.len());
        held.shrink(old * size_of::<T>());
        let actual = v.capacity();
        if actual > next {
            held.try_grow((actual - next) * size_of::<T>())?;
        }
    }
    v.push(val);
    Ok(())
}

fn set_insert_charged<T: Eq + std::hash::Hash>(
    set: &mut FxHashSet<T>,
    held: &mut Held,
    val: T,
) -> Result<bool, BudgetFailure> {
    if set.contains(&val) {
        return Ok(false);
    }
    let (cap, len) = (set.capacity(), set.len());
    let to = table_grown(cap, len, 1);
    if to != cap {
        let next_bytes = table_bytes(to, size_of::<T>());
        held.try_grow(next_bytes)?;
        set.reserve(1);
        held.shrink(table_bytes(cap, size_of::<T>()) + next_bytes);
        held.try_grow(table_bytes(set.capacity(), size_of::<T>()))?;
    }
    Ok(set.insert(val))
}

fn map_reserve_one_charged<K: Eq + std::hash::Hash, V>(
    map: &mut FxHashMap<K, V>,
    held: &mut Held,
) -> Result<(), BudgetFailure> {
    let (cap, len) = (map.capacity(), map.len());
    let to = table_grown(cap, len, 1);
    if to != cap {
        let next_bytes = table_bytes(to, size_of::<(K, V)>());
        held.try_grow(next_bytes)?;
        map.reserve(1);
        held.shrink(table_bytes(cap, size_of::<(K, V)>()) + next_bytes);
        held.try_grow(table_bytes(map.capacity(), size_of::<(K, V)>()))?;
    }
    Ok(())
}

/// Scan all visible triples matching `(s, Some(p), o)` in `[lo, hi)`, base tier first
/// (in deterministic sorted order) and then derived tier (in ascending row ID order).
/// Polls cancellation/deadlines every 1,024 triples and pre-charges any derived-tier
/// candidate spill into `held`.
#[allow(clippy::too_many_arguments)]
fn scan_triples<F>(
    g: &Graph,
    memo: &mut BaseMemo<'_>,
    s: Option<u64>,
    p: u64,
    o: Option<u64>,
    lo: u32,
    hi: u32,
    held: &mut Held,
    poll: &mut Poll<'_>,
    mut f: F,
) -> anyhow::Result<()>
where
    F: FnMut(Triple, &mut Held, &mut Poll<'_>) -> anyhow::Result<bool>,
{
    if g.is_hidden(p) || g.equiv().is_some_and(|e| e.same_as_id() == p) {
        return Ok(());
    }
    let mut err: Option<anyhow::Error> = None;
    let mut stopped = false;
    if g.reads_base(lo, hi)
        && let Some(base) = g.base()
    {
        let res = base.for_each_with(&mut memo.memo, s, Some(p), o, |t| {
            if !g.base_triple_visible(&t) {
                return true;
            }
            if let Err(e) = poll.tick() {
                err = Some(e);
                return false;
            }
            match f(t, held, poll) {
                Ok(true) => true,
                Ok(false) => {
                    stopped = true;
                    false
                }
                Err(e) => {
                    err = Some(e);
                    false
                }
            }
        });
        if let Some(e) = err {
            return Err(e);
        }
        res?;
        if stopped {
            return Ok(());
        }
    }
    let (cands, spilled) = g.try_cands_charged(s, Some(p), o, lo, hi, held)?;
    let has_dead = g.dead_rows() > 0;
    cands.try_each(|row| {
        if let Err(e) = poll.tick() {
            err = Some(e);
            return false;
        }
        if has_dead && !g.alive(row) {
            return true;
        }
        let t = g.triple(row);
        match f(t, held, poll) {
            Ok(true) => true,
            Ok(false) => {
                stopped = true;
                false
            }
            Err(e) => {
                err = Some(e);
                false
            }
        }
    });
    drop(cands);
    if spilled > 0 {
        held.shrink(spilled);
    }
    if let Some(e) = err {
        return Err(e);
    }
    Ok(())
}

/// Like [`scan_triples`], charging candidate spills to `emitter.work_held` and passing
/// `emitter` and `poll` into `f`.
#[allow(clippy::too_many_arguments)]
fn scan_triples_emit<F>(
    g: &Graph,
    memo: &mut BaseMemo<'_>,
    s: Option<u64>,
    p: u64,
    o: Option<u64>,
    lo: u32,
    hi: u32,
    emitter: &mut Emitter<'_>,
    poll: &mut Poll<'_>,
    mut f: F,
) -> anyhow::Result<()>
where
    F: FnMut(Triple, &mut Emitter<'_>, &mut Poll<'_>) -> anyhow::Result<bool>,
{
    if g.is_hidden(p) || g.equiv().is_some_and(|e| e.same_as_id() == p) {
        return Ok(());
    }
    let mut err: Option<anyhow::Error> = None;
    let mut stopped = false;
    if g.reads_base(lo, hi)
        && let Some(base) = g.base()
    {
        let res = base.for_each_with(&mut memo.memo, s, Some(p), o, |t| {
            if !g.base_triple_visible(&t) {
                return true;
            }
            if let Err(e) = poll.tick() {
                err = Some(e);
                return false;
            }
            match f(t, emitter, poll) {
                Ok(true) => true,
                Ok(false) => {
                    stopped = true;
                    false
                }
                Err(e) => {
                    err = Some(e);
                    false
                }
            }
        });
        if let Some(e) = err {
            return Err(e);
        }
        res?;
        if stopped {
            return Ok(());
        }
    }
    let (cands, spilled) = g.try_cands_charged(s, Some(p), o, lo, hi, emitter.work_held)?;
    let has_dead = g.dead_rows() > 0;
    cands.try_each(|row| {
        if let Err(e) = poll.tick() {
            err = Some(e);
            return false;
        }
        if has_dead && !g.alive(row) {
            return true;
        }
        let t = g.triple(row);
        match f(t, emitter, poll) {
            Ok(true) => true,
            Ok(false) => {
                stopped = true;
                false
            }
            Err(e) => {
                err = Some(e);
                false
            }
        }
    });
    drop(cands);
    if spilled > 0 {
        emitter.work_held.shrink(spilled);
    }
    if let Some(e) = err {
        return Err(e);
    }
    Ok(())
}

/// Check whether `[s, p, o]` holds in `[0, de)` respecting `equiv` and `is_hidden`.
#[inline]
fn holds_triple(g: &Graph, memo: &mut BaseMemo<'_>, t: &Triple, de: u32) -> anyhow::Result<bool> {
    if g.is_hidden(t[1]) || g.equiv().is_some_and(|e| e.same_as_id() == t[1]) {
        return Ok(false);
    }
    g.try_holds_before(&mut memo.memo, t, de)
}

// ====================================================== BucketAnchor & Emitter ===

/// Extra state attached to a [`BucketAnchor`] only when the anchor term itself is a
/// literal (possible only for rules without `notLiteral` on generalized RDF graphs).
struct LiteralAnchor {
    alt: Option<u64>,
    deferred: Vec<u64>,
}

/// Spanning-star anchor for one equality bucket. Holds 16 bytes on the common non-literal
/// path and emits strictly `k - 1` spanning edges for a `k`-member bucket.
struct BucketAnchor {
    first: u64,
    lit: Option<Box<LiteralAnchor>>,
}

impl BucketAnchor {
    fn new(
        y: u64,
        terms: &Terms,
        not_literal: bool,
        work_held: &mut Held,
    ) -> Result<Self, BudgetFailure> {
        let lit = if !not_literal && terms.kind(y) == Kind::Literal {
            work_held.try_grow(size_of::<LiteralAnchor>())?;
            Some(Box::new(LiteralAnchor {
                alt: None,
                deferred: Vec::new(),
            }))
        } else {
            None
        };
        Ok(Self { first: y, lit })
    }

    /// Feed a candidate member `y` into this bucket, emitting at most one grounded
    /// spanning-tree edge `(anchor, y)` (or draining deferred value-equal literals when
    /// the first non-value-equal partner arrives).
    fn feed(&mut self, y: u64, emitter: &mut Emitter<'_>) -> anyhow::Result<bool> {
        if y == self.first {
            return Ok(true);
        }
        let Some(lit) = self.lit.as_mut() else {
            return emitter.emit_edge(self.first, y);
        };
        if !same_value(emitter.terms, self.first, y) {
            if !emitter.emit_edge(self.first, y)? {
                return Ok(false);
            }
            if lit.alt.is_none() {
                lit.alt = Some(y);
                let deferred = std::mem::take(&mut lit.deferred);
                let cap_bytes = deferred.capacity() * size_of::<u64>();
                for d in deferred {
                    if !same_value(emitter.terms, y, d) && !emitter.emit_edge(y, d)? {
                        emitter.work_held.shrink(cap_bytes);
                        return Ok(false);
                    }
                }
                emitter.work_held.shrink(cap_bytes);
            }
            return Ok(true);
        }
        if let Some(alt) = lit.alt {
            if !same_value(emitter.terms, alt, y) {
                return emitter.emit_edge(alt, y);
            }
        } else if !lit.deferred.contains(&y) {
            push_charged(&mut lit.deferred, emitter.work_held, y)?;
        }
        Ok(true)
    }
}

struct Emitter<'a> {
    g: &'a Graph,
    terms: &'a Terms,
    same_as: u64,
    max_out: usize,
    out: &'a mut Vec<Triple>,
    out_held: &'a mut Held,
    seen: &'a mut FxHashSet<[u64; 2]>,
    work_held: &'a mut Held,
}

impl Emitter<'_> {
    /// Emit one grounded spanning edge `[u, owl:sameAs, v]`, canonicalized and
    /// deduplicated. Returns `Ok(false)` when `max_out` is exceeded.
    fn emit_edge(&mut self, u: u64, v: u64) -> anyhow::Result<bool> {
        let (a, b) = if let Some(eq) = self.g.equiv() {
            let ra = eq.rep(u);
            let rb = eq.rep(v);
            if ra == rb {
                return Ok(true);
            }
            (ra, rb)
        } else {
            if u == v {
                return Ok(true);
            }
            (u, v)
        };
        let pair = if a < b { [a, b] } else { [b, a] };
        let triple = [pair[0], self.same_as, pair[1]];
        if self.g.equiv().is_none() && self.g.known(&triple) {
            return Ok(true);
        }
        if !set_insert_charged(self.seen, self.work_held, pair)? {
            return Ok(true);
        }
        push_charged(self.out, self.out_held, triple)?;
        Ok(self.out.len() <= self.max_out)
    }
}

/// Feed `(key, member)` into a bucket map keyed by `K`.
fn feed_map_bucket<K: Eq + std::hash::Hash>(
    anchors: &mut FxHashMap<K, BucketAnchor>,
    key: K,
    member: u64,
    not_literal: bool,
    emitter: &mut Emitter<'_>,
) -> anyhow::Result<bool> {
    if not_literal && emitter.terms.kind(member) == Kind::Literal {
        return Ok(true);
    }
    if let Some(anchor) = anchors.get_mut(&key) {
        return anchor.feed(member, emitter);
    }
    map_reserve_one_charged(anchors, emitter.work_held)?;
    let anchor = BucketAnchor::new(member, emitter.terms, not_literal, emitter.work_held)?;
    anchors.insert(key, anchor);
    Ok(true)
}

/// Feed `member` into a single stack-local bucket anchor.
#[inline]
fn feed_single_bucket(
    anchor: &mut Option<BucketAnchor>,
    member: u64,
    not_literal: bool,
    emitter: &mut Emitter<'_>,
) -> anyhow::Result<bool> {
    if not_literal && emitter.terms.kind(member) == Kind::Literal {
        return Ok(true);
    }
    match anchor {
        Some(a) => a.feed(member, emitter),
        None => {
            *anchor = Some(BucketAnchor::new(
                member,
                emitter.terms,
                not_literal,
                emitter.work_held,
            )?);
            Ok(true)
        }
    }
}

// ====================================================== Schema collectors ===

/// Collect all properties `p` with `(p, rdf:type, class_id)` in `[0, de)`, paired with
/// whether that typing triple is new (in `[ds, de)` or `naive`), sorted deterministically.
#[allow(clippy::too_many_arguments)]
fn collect_typed_props(
    g: &Graph,
    rdf_type: u64,
    class_id: u64,
    naive: bool,
    ds: u32,
    de: u32,
    held: &mut Held,
    poll: &mut Poll<'_>,
) -> anyhow::Result<Vec<(u64, bool)>> {
    let mut memo = BaseMemo::new(g);
    let mut new_set: FxHashSet<u64> = FxHashSet::default();
    if !naive && g.count_p(rdf_type, ds, de) > 0 {
        scan_triples(
            g,
            &mut memo,
            None,
            rdf_type,
            Some(class_id),
            ds,
            de,
            held,
            poll,
            |t, held, _| {
                set_insert_charged(&mut new_set, held, t[0])?;
                Ok(true)
            },
        )?;
    }
    let mut props: Vec<(u64, bool)> = Vec::new();
    scan_triples(
        g,
        &mut memo,
        None,
        rdf_type,
        Some(class_id),
        0,
        de,
        held,
        poll,
        |t, held, _| {
            let p = t[0];
            if !g.is_hidden(p) && !g.equiv().is_some_and(|e| e.same_as_id() == p) {
                let is_new = naive || new_set.contains(&p);
                push_charged(&mut props, held, (p, is_new))?;
            }
            Ok(true)
        },
    )?;
    props.sort_unstable();
    // Deduplicate by property ID, preserving `is_new = true` if any entry is new.
    let mut out: Vec<(u64, bool)> = Vec::new();
    for (p, is_new) in props {
        if let Some(last) = out.last_mut()
            && last.0 == p
        {
            last.1 |= is_new;
            continue;
        }
        push_charged(&mut out, held, (p, is_new))?;
    }
    Ok(out)
}

/// Collect `(prop, sorted_restrictions)` for `cls-maxc2` or `cls-maxqc4`.
#[allow(clippy::too_many_arguments)]
fn collect_max_card_groups(
    g: &Graph,
    terms: &Terms,
    card_pred: u64,
    on_prop_pred: u64,
    req_class: Option<(u64, u64)>,
    one_const: u64,
    de: u32,
    held: &mut Held,
    poll: &mut Poll<'_>,
) -> anyhow::Result<Vec<(u64, Vec<u64>)>> {
    let mut memo = BaseMemo::new(g);
    let mut check_memo = BaseMemo::new(g);
    let mut pairs: Vec<(u64, u64)> = Vec::new(); // (prop, restriction)
    scan_triples(
        g,
        &mut memo,
        None,
        card_pred,
        None,
        0,
        de,
        held,
        poll,
        |t, held, poll| {
            if !same_value(terms, t[2], one_const) {
                return Ok(true);
            }
            let r = t[0];
            if let Some((on_class_pred, target_class)) = req_class
                && !holds_triple(g, &mut check_memo, &[r, on_class_pred, target_class], de)?
            {
                return Ok(true);
            }
            let mut inner_memo = BaseMemo::new(g);
            scan_triples(
                g,
                &mut inner_memo,
                Some(r),
                on_prop_pred,
                None,
                0,
                de,
                held,
                poll,
                |pt, held, _| {
                    let p = pt[2];
                    if !g.is_hidden(p) && !g.equiv().is_some_and(|e| e.same_as_id() == p) {
                        push_charged(&mut pairs, held, (p, r))?;
                    }
                    Ok(true)
                },
            )?;
            Ok(true)
        },
    )?;
    pairs.sort_unstable();
    pairs.dedup();
    let mut groups: Vec<(u64, Vec<u64>)> = Vec::new();
    for (p, r) in pairs {
        if let Some(last) = groups.last_mut()
            && last.0 == p
        {
            push_charged(&mut last.1, held, r)?;
        } else {
            let mut v = Vec::new();
            push_charged(&mut v, held, r)?;
            push_charged(&mut groups, held, (p, v))?;
        }
    }
    Ok(groups)
}

type MaxQCardGroup = ((u64, u64), Vec<u64>);
type KeySchema = (u64, SmallVec<[u64; 4]>, usize);

/// Collect `((prop, qual_class), sorted_restrictions)` for `cls-maxqc3`.
#[allow(clippy::too_many_arguments)]
fn collect_max_qcard_groups(
    g: &Graph,
    terms: &Terms,
    qcard_pred: u64,
    on_prop_pred: u64,
    on_class_pred: u64,
    one_const: u64,
    de: u32,
    held: &mut Held,
    poll: &mut Poll<'_>,
) -> anyhow::Result<Vec<MaxQCardGroup>> {
    let mut memo = BaseMemo::new(g);
    let mut triples: Vec<(u64, u64, u64)> = Vec::new(); // (prop, qual_class, restriction)
    scan_triples(
        g,
        &mut memo,
        None,
        qcard_pred,
        None,
        0,
        de,
        held,
        poll,
        |t, held, poll| {
            if !same_value(terms, t[2], one_const) {
                return Ok(true);
            }
            let r = t[0];
            let mut props: Vec<u64> = Vec::new();
            let mut p_memo = BaseMemo::new(g);
            scan_triples(
                g,
                &mut p_memo,
                Some(r),
                on_prop_pred,
                None,
                0,
                de,
                held,
                poll,
                |pt, held, _| {
                    let p = pt[2];
                    if !g.is_hidden(p) && !g.equiv().is_some_and(|e| e.same_as_id() == p) {
                        push_charged(&mut props, held, p)?;
                    }
                    Ok(true)
                },
            )?;
            if props.is_empty() {
                return Ok(true);
            }
            let mut c_memo = BaseMemo::new(g);
            scan_triples(
                g,
                &mut c_memo,
                Some(r),
                on_class_pred,
                None,
                0,
                de,
                held,
                poll,
                |ct, held, _| {
                    let c = ct[2];
                    for &p in &props {
                        push_charged(&mut triples, held, (p, c, r))?;
                    }
                    Ok(true)
                },
            )?;
            Ok(true)
        },
    )?;
    triples.sort_unstable();
    triples.dedup();
    let mut groups: Vec<((u64, u64), Vec<u64>)> = Vec::new();
    for (p, c, r) in triples {
        if let Some(last) = groups.last_mut()
            && last.0 == (p, c)
        {
            push_charged(&mut last.1, held, r)?;
        } else {
            let mut v = Vec::new();
            push_charged(&mut v, held, r)?;
            push_charged(&mut groups, held, ((p, c), v))?;
        }
    }
    Ok(groups)
}

/// Collect `(class, deduplicated_sorted_props, original_path_len)` for all simple RDF
/// list paths from `(class, owl:hasKey, head)` to `rdf:nil`.
#[allow(clippy::too_many_arguments)]
fn collect_has_key_schemas(
    g: &Graph,
    vocab: &Vocab,
    want_1: bool,
    want_2: bool,
    want_multi: bool,
    de: u32,
    held: &mut Held,
    poll: &mut Poll<'_>,
) -> anyhow::Result<Vec<KeySchema>> {
    let mut memo = BaseMemo::new(g);
    let mut heads: Vec<(u64, u64)> = Vec::new();
    scan_triples(
        g,
        &mut memo,
        None,
        vocab.owl_has_key,
        None,
        0,
        de,
        held,
        poll,
        |t, held, _| {
            push_charged(&mut heads, held, (t[0], t[2]))?;
            Ok(true)
        },
    )?;
    heads.sort_unstable();
    heads.dedup();

    let mut out: Vec<(u64, SmallVec<[u64; 4]>, usize)> = Vec::new();
    for (class, head) in heads {
        let mut visited: SmallVec<[u64; 16]> = SmallVec::new();
        let mut props: SmallVec<[u64; 8]> = SmallVec::new();
        let mut paths_seen = 0usize;
        walk_key_list(
            g,
            vocab,
            class,
            head,
            de,
            want_1,
            want_2,
            want_multi,
            &mut visited,
            &mut props,
            &mut paths_seen,
            &mut out,
            held,
            poll,
        )?;
    }
    out.sort_unstable();
    out.dedup();
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn walk_key_list(
    g: &Graph,
    vocab: &Vocab,
    class: u64,
    cell: u64,
    de: u32,
    want_1: bool,
    want_2: bool,
    want_multi: bool,
    visited: &mut SmallVec<[u64; 16]>,
    props: &mut SmallVec<[u64; 8]>,
    paths_seen: &mut usize,
    out: &mut Vec<(u64, SmallVec<[u64; 4]>, usize)>,
    held: &mut Held,
    poll: &mut Poll<'_>,
) -> anyhow::Result<()> {
    poll.tick()?;
    if *paths_seen >= MAX_KEY_LIST_PATHS || visited.contains(&cell) {
        return Ok(());
    }
    // If we only want lengths 1 and 2 (multi disabled), stop descending past length 2.
    let max_len = if want_multi {
        usize::MAX
    } else if want_2 {
        2
    } else if want_1 {
        1
    } else {
        0
    };
    if props.len() >= max_len {
        return Ok(());
    }
    let mut firsts: Vec<u64> = Vec::new();
    let mut f_memo = BaseMemo::new(g);
    scan_triples(
        g,
        &mut f_memo,
        Some(cell),
        vocab.rdf_first,
        None,
        0,
        de,
        held,
        poll,
        |t, held, _| {
            let p = t[2];
            if !g.is_hidden(p) && !g.equiv().is_some_and(|e| e.same_as_id() == p) {
                push_charged(&mut firsts, held, p)?;
            }
            Ok(true)
        },
    )?;
    if firsts.is_empty() {
        return Ok(());
    }
    firsts.sort_unstable();
    firsts.dedup();

    let mut rests: Vec<u64> = Vec::new();
    let mut r_memo = BaseMemo::new(g);
    scan_triples(
        g,
        &mut r_memo,
        Some(cell),
        vocab.rdf_rest,
        None,
        0,
        de,
        held,
        poll,
        |t, held, _| {
            push_charged(&mut rests, held, t[2])?;
            Ok(true)
        },
    )?;
    if rests.is_empty() {
        return Ok(());
    }
    rests.sort_unstable();
    rests.dedup();

    visited.push(cell);
    for p in firsts {
        props.push(p);
        let len = props.len();
        for &next in &rests {
            if next == vocab.rdf_nil {
                let wanted = match len {
                    1 => want_1,
                    2 => want_2,
                    _ => want_multi,
                };
                if wanted {
                    let mut dedup_props: SmallVec<[u64; 4]> =
                        SmallVec::from_slice(props.as_slice());
                    dedup_props.sort_unstable();
                    dedup_props.dedup();
                    push_charged(out, held, (class, dedup_props, len))?;
                    *paths_seen += 1;
                }
            } else if len < max_len {
                walk_key_list(
                    g, vocab, class, next, de, want_1, want_2, want_multi, visited, props,
                    paths_seen, out, held, poll,
                )?;
            }
        }
        props.pop();
    }
    visited.pop();
    Ok(())
}

// ====================================================== Rule evaluators ===

/// `prp-fp`: bucket by subject `x` for functional property `prop`.
#[allow(clippy::too_many_arguments)]
fn eval_functional(
    g: &Graph,
    _terms: &Terms,
    prop: u64,
    not_literal: bool,
    full: bool,
    ds: u32,
    de: u32,
    emitter: &mut Emitter<'_>,
    poll: &mut Poll<'_>,
) -> anyhow::Result<()> {
    let mut memo = BaseMemo::new(g);
    if !full {
        let total_p = g.count_p(prop, 0, de);
        let delta_p = g.count_p(prop, ds, de);
        if delta_p == 0 {
            return Ok(());
        }
        if delta_p.saturating_mul(4) < total_p {
            let mut subjects: Vec<u64> = Vec::new();
            scan_triples(
                g,
                &mut memo,
                None,
                prop,
                None,
                ds,
                de,
                emitter.work_held,
                poll,
                |t, held, _| {
                    if !not_literal || emitter.terms.kind(t[2]) != Kind::Literal {
                        push_charged(&mut subjects, held, t[0])?;
                    }
                    Ok(true)
                },
            )?;
            subjects.sort_unstable();
            subjects.dedup();
            for x in subjects {
                poll.tick()?;
                let mut anchor: Option<BucketAnchor> = None;
                let mut hit_cap = false;
                scan_triples_emit(
                    g,
                    &mut memo,
                    Some(x),
                    prop,
                    None,
                    0,
                    de,
                    emitter,
                    poll,
                    |t, emitter, _| {
                        let go = feed_single_bucket(&mut anchor, t[2], not_literal, emitter)?;
                        if !go {
                            hit_cap = true;
                        }
                        Ok(go)
                    },
                )?;
                if hit_cap {
                    return Ok(());
                }
            }
            return Ok(());
        }
    }
    let mut anchors: FxHashMap<u64, BucketAnchor> = FxHashMap::default();
    scan_triples_emit(
        g,
        &mut memo,
        None,
        prop,
        None,
        0,
        de,
        emitter,
        poll,
        |t, emitter, _| feed_map_bucket(&mut anchors, t[0], t[2], not_literal, emitter),
    )?;
    Ok(())
}

/// `prp-ifp`: bucket by object `y` for inverse-functional property `prop`.
#[allow(clippy::too_many_arguments)]
fn eval_inverse_functional(
    g: &Graph,
    _terms: &Terms,
    prop: u64,
    not_literal: bool,
    full: bool,
    ds: u32,
    de: u32,
    emitter: &mut Emitter<'_>,
    poll: &mut Poll<'_>,
) -> anyhow::Result<()> {
    let mut memo = BaseMemo::new(g);
    if !full {
        let total_p = g.count_p(prop, 0, de);
        let delta_p = g.count_p(prop, ds, de);
        if delta_p == 0 {
            return Ok(());
        }
        if delta_p.saturating_mul(4) < total_p {
            let mut objects: Vec<u64> = Vec::new();
            scan_triples(
                g,
                &mut memo,
                None,
                prop,
                None,
                ds,
                de,
                emitter.work_held,
                poll,
                |t, held, _| {
                    if !not_literal || emitter.terms.kind(t[0]) != Kind::Literal {
                        push_charged(&mut objects, held, t[2])?;
                    }
                    Ok(true)
                },
            )?;
            objects.sort_unstable();
            objects.dedup();
            for y in objects {
                poll.tick()?;
                let mut anchor: Option<BucketAnchor> = None;
                let mut hit_cap = false;
                scan_triples_emit(
                    g,
                    &mut memo,
                    None,
                    prop,
                    Some(y),
                    0,
                    de,
                    emitter,
                    poll,
                    |t, emitter, _| {
                        let go = feed_single_bucket(&mut anchor, t[0], not_literal, emitter)?;
                        if !go {
                            hit_cap = true;
                        }
                        Ok(go)
                    },
                )?;
                if hit_cap {
                    return Ok(());
                }
            }
            return Ok(());
        }
    }
    let mut anchors: FxHashMap<u64, BucketAnchor> = FxHashMap::default();
    scan_triples_emit(
        g,
        &mut memo,
        None,
        prop,
        None,
        0,
        de,
        emitter,
        poll,
        |t, emitter, _| feed_map_bucket(&mut anchors, t[2], t[0], not_literal, emitter),
    )?;
    Ok(())
}

/// `cls-maxc2`, `cls-maxqc3`, `cls-maxqc4`: bucket by subject `u` with `(u, rdf:type, r)`
/// for some `r in restrictions` (and optional `(y, rdf:type, qual_class)` for `cls-maxqc3`).
#[allow(clippy::too_many_arguments)]
fn eval_max_card(
    g: &Graph,
    _terms: &Terms,
    rdf_type: u64,
    prop: u64,
    restrictions: &[u64],
    qual_class: Option<u64>,
    not_literal: bool,
    full: bool,
    ds: u32,
    de: u32,
    emitter: &mut Emitter<'_>,
    poll: &mut Poll<'_>,
) -> anyhow::Result<()> {
    let mut memo = BaseMemo::new(g);
    let mut check_memo = BaseMemo::new(g);
    let subject_in_restrictions = |u: u64, cm: &mut BaseMemo<'_>| -> anyhow::Result<bool> {
        for &r in restrictions {
            if holds_triple(g, cm, &[u, rdf_type, r], de)? {
                return Ok(true);
            }
        }
        Ok(false)
    };
    let member_qualifies = |y: u64, terms: &Terms, cm: &mut BaseMemo<'_>| -> anyhow::Result<bool> {
        if not_literal && terms.kind(y) == Kind::Literal {
            return Ok(false);
        }
        if let Some(qc) = qual_class {
            return holds_triple(g, cm, &[y, rdf_type, qc], de);
        }
        Ok(true)
    };

    if !full {
        // Collect touched subjects `u` from delta `(u, rdf:type, r)`, delta `(u, prop, y)`,
        // and (for cls-maxqc3) delta `(y, rdf:type, qual_class)`.
        let mut touched: Vec<u64> = Vec::new();
        if g.count_p(rdf_type, ds, de) > 0 {
            for &r in restrictions {
                scan_triples(
                    g,
                    &mut memo,
                    None,
                    rdf_type,
                    Some(r),
                    ds,
                    de,
                    emitter.work_held,
                    poll,
                    |t, held, _| {
                        push_charged(&mut touched, held, t[0])?;
                        Ok(true)
                    },
                )?;
            }
            if let Some(qc) = qual_class {
                let mut rev_memo = BaseMemo::new(g);
                scan_triples(
                    g,
                    &mut memo,
                    None,
                    rdf_type,
                    Some(qc),
                    ds,
                    de,
                    emitter.work_held,
                    poll,
                    |t, held, poll| {
                        let y = t[0];
                        scan_triples(
                            g,
                            &mut rev_memo,
                            None,
                            prop,
                            Some(y),
                            0,
                            de,
                            held,
                            poll,
                            |pt, held, _| {
                                if subject_in_restrictions(pt[0], &mut check_memo)? {
                                    push_charged(&mut touched, held, pt[0])?;
                                }
                                Ok(true)
                            },
                        )?;
                        Ok(true)
                    },
                )?;
            }
        }
        if g.count_p(prop, ds, de) > 0 {
            let terms = emitter.terms;
            scan_triples(
                g,
                &mut memo,
                None,
                prop,
                None,
                ds,
                de,
                emitter.work_held,
                poll,
                |t, held, _| {
                    if member_qualifies(t[2], terms, &mut check_memo)?
                        && subject_in_restrictions(t[0], &mut check_memo)?
                    {
                        push_charged(&mut touched, held, t[0])?;
                    }
                    Ok(true)
                },
            )?;
        }
        touched.sort_unstable();
        touched.dedup();
        for u in touched {
            poll.tick()?;
            let mut anchor: Option<BucketAnchor> = None;
            let mut hit_cap = false;
            scan_triples_emit(
                g,
                &mut memo,
                Some(u),
                prop,
                None,
                0,
                de,
                emitter,
                poll,
                |t, emitter, _| {
                    if !member_qualifies(t[2], emitter.terms, &mut check_memo)? {
                        return Ok(true);
                    }
                    let go = feed_single_bucket(&mut anchor, t[2], not_literal, emitter)?;
                    if !go {
                        hit_cap = true;
                    }
                    Ok(go)
                },
            )?;
            if hit_cap {
                return Ok(());
            }
        }
        return Ok(());
    }

    // Full pass: scan all `(u, prop, y)` triples and filter by restriction & qual class,
    // grouping into `anchors` keyed by `u`. This stays O(|facts(prop)|) even if the
    // restriction class has far more instances than `prop` has edges.
    let mut anchors: FxHashMap<u64, BucketAnchor> = FxHashMap::default();
    let mut known_in: FxHashMap<u64, bool> = FxHashMap::default();
    scan_triples_emit(
        g,
        &mut memo,
        None,
        prop,
        None,
        0,
        de,
        emitter,
        poll,
        |t, emitter, _| {
            let u = t[0];
            let y = t[2];
            if !member_qualifies(y, emitter.terms, &mut check_memo)? {
                return Ok(true);
            }
            let in_r = match known_in.get(&u) {
                Some(&yes) => yes,
                None => {
                    let yes = subject_in_restrictions(u, &mut check_memo)?;
                    map_reserve_one_charged(&mut known_in, emitter.work_held)?;
                    known_in.insert(u, yes);
                    yes
                }
            };
            if !in_r {
                return Ok(true);
            }
            feed_map_bucket(&mut anchors, u, y, not_literal, emitter)
        },
    )?;
    Ok(())
}

/// `prp-key` (1, 2, or 3+ properties): bucket individuals of `class` by key tuple
/// `(z_0, ..., z_{k-1})`.
#[allow(clippy::too_many_arguments)]
fn eval_has_key(
    g: &Graph,
    _terms: &Terms,
    rdf_type: u64,
    class: u64,
    props: &[u64],
    not_literal: bool,
    full: bool,
    ds: u32,
    de: u32,
    emitter: &mut Emitter<'_>,
    poll: &mut Poll<'_>,
) -> anyhow::Result<()> {
    debug_assert!(!props.is_empty());
    if props.len() == 1 {
        return eval_has_key_1(
            g,
            rdf_type,
            class,
            props[0],
            not_literal,
            full,
            ds,
            de,
            emitter,
            poll,
        );
    }

    // Order properties by ascending total count (ties broken by predicate ID) so the
    // outermost scan is the most selective property.
    let mut ordered: SmallVec<[u64; 4]> = SmallVec::from_slice(props);
    ordered.sort_unstable_by_key(|&p| (g.count_p(p, 0, de), p));
    if g.count_p(ordered[0], 0, de) == 0 {
        return Ok(());
    }

    if !full {
        let any_delta =
            g.count_p(rdf_type, ds, de) > 0 || ordered.iter().any(|&p| g.count_p(p, ds, de) > 0);
        if !any_delta {
            return Ok(());
        }
        // Collect touched subjects `x` from delta `(x, rdf:type, class)` or any delta `(x, p_i, _)`.
        let mut memo = BaseMemo::new(g);
        let mut check_memo = BaseMemo::new(g);
        let mut touched_x: Vec<u64> = Vec::new();
        if g.count_p(rdf_type, ds, de) > 0 {
            scan_triples(
                g,
                &mut memo,
                None,
                rdf_type,
                Some(class),
                ds,
                de,
                emitter.work_held,
                poll,
                |t, held, _| {
                    push_charged(&mut touched_x, held, t[0])?;
                    Ok(true)
                },
            )?;
        }
        for &p in &ordered {
            if g.count_p(p, ds, de) > 0 {
                scan_triples(
                    g,
                    &mut memo,
                    None,
                    p,
                    None,
                    ds,
                    de,
                    emitter.work_held,
                    poll,
                    |t, held, _| {
                        if holds_triple(g, &mut check_memo, &[t[0], rdf_type, class], de)? {
                            push_charged(&mut touched_x, held, t[0])?;
                        }
                        Ok(true)
                    },
                )?;
            }
        }
        if touched_x.is_empty() {
            return Ok(());
        }
        touched_x.sort_unstable();
        touched_x.dedup();
        // If few individuals were touched compared to the smallest key property, probe
        // only their key tuples; otherwise fall through to the linear full-bucket pass.
        if touched_x.len().saturating_mul(4) < g.count_p(ordered[0], 0, de) {
            return eval_has_key_multi_delta(
                g,
                rdf_type,
                class,
                &ordered,
                &touched_x,
                not_literal,
                de,
                emitter,
                poll,
            );
        }
    }

    if ordered.len() == 2 {
        eval_has_key_2_full(
            g,
            rdf_type,
            class,
            ordered[0],
            ordered[1],
            not_literal,
            de,
            emitter,
            poll,
        )
    } else {
        eval_has_key_n_full(g, rdf_type, class, &ordered, not_literal, de, emitter, poll)
    }
}

#[allow(clippy::too_many_arguments)]
fn eval_has_key_1(
    g: &Graph,
    rdf_type: u64,
    class: u64,
    prop: u64,
    not_literal: bool,
    full: bool,
    ds: u32,
    de: u32,
    emitter: &mut Emitter<'_>,
    poll: &mut Poll<'_>,
) -> anyhow::Result<()> {
    let mut memo = BaseMemo::new(g);
    let mut check_memo = BaseMemo::new(g);
    if !full {
        let mut touched_z: Vec<u64> = Vec::new();
        if g.count_p(rdf_type, ds, de) > 0 {
            let mut val_memo = BaseMemo::new(g);
            scan_triples(
                g,
                &mut memo,
                None,
                rdf_type,
                Some(class),
                ds,
                de,
                emitter.work_held,
                poll,
                |t, held, poll| {
                    scan_triples(
                        g,
                        &mut val_memo,
                        Some(t[0]),
                        prop,
                        None,
                        0,
                        de,
                        held,
                        poll,
                        |pt, held, _| {
                            push_charged(&mut touched_z, held, pt[2])?;
                            Ok(true)
                        },
                    )?;
                    Ok(true)
                },
            )?;
        }
        if g.count_p(prop, ds, de) > 0 {
            scan_triples(
                g,
                &mut memo,
                None,
                prop,
                None,
                ds,
                de,
                emitter.work_held,
                poll,
                |t, held, _| {
                    if holds_triple(g, &mut check_memo, &[t[0], rdf_type, class], de)? {
                        push_charged(&mut touched_z, held, t[2])?;
                    }
                    Ok(true)
                },
            )?;
        }
        if touched_z.is_empty() {
            return Ok(());
        }
        touched_z.sort_unstable();
        touched_z.dedup();
        if touched_z.len().saturating_mul(4) < g.count_p(prop, 0, de) {
            for z in touched_z {
                poll.tick()?;
                let mut anchor: Option<BucketAnchor> = None;
                let mut hit_cap = false;
                scan_triples_emit(
                    g,
                    &mut memo,
                    None,
                    prop,
                    Some(z),
                    0,
                    de,
                    emitter,
                    poll,
                    |t, emitter, _| {
                        if !holds_triple(g, &mut check_memo, &[t[0], rdf_type, class], de)? {
                            return Ok(true);
                        }
                        let go = feed_single_bucket(&mut anchor, t[0], not_literal, emitter)?;
                        if !go {
                            hit_cap = true;
                        }
                        Ok(go)
                    },
                )?;
                if hit_cap {
                    return Ok(());
                }
            }
            return Ok(());
        }
    }

    let mut anchors: FxHashMap<u64, BucketAnchor> = FxHashMap::default();
    let mut in_class: FxHashMap<u64, bool> = FxHashMap::default();
    scan_triples_emit(
        g,
        &mut memo,
        None,
        prop,
        None,
        0,
        de,
        emitter,
        poll,
        |t, emitter, _| {
            let x = t[0];
            let z = t[2];
            let ok = match in_class.get(&x) {
                Some(&yes) => yes,
                None => {
                    let yes = holds_triple(g, &mut check_memo, &[x, rdf_type, class], de)?;
                    map_reserve_one_charged(&mut in_class, emitter.work_held)?;
                    in_class.insert(x, yes);
                    yes
                }
            };
            if !ok {
                return Ok(true);
            }
            feed_map_bucket(&mut anchors, z, x, not_literal, emitter)
        },
    )?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn eval_has_key_2_full(
    g: &Graph,
    rdf_type: u64,
    class: u64,
    p0: u64,
    p1: u64,
    not_literal: bool,
    de: u32,
    emitter: &mut Emitter<'_>,
    poll: &mut Poll<'_>,
) -> anyhow::Result<()> {
    let mut memo0 = BaseMemo::new(g);
    let mut memo1 = BaseMemo::new(g);
    let mut check_memo = BaseMemo::new(g);
    let mut anchors: FxHashMap<[u64; 2], BucketAnchor> = FxHashMap::default();
    let mut in_class: FxHashMap<u64, bool> = FxHashMap::default();
    scan_triples_emit(
        g,
        &mut memo0,
        None,
        p0,
        None,
        0,
        de,
        emitter,
        poll,
        |t0, emitter, poll| {
            let x = t0[0];
            let z0 = t0[2];
            if not_literal && emitter.terms.kind(x) == Kind::Literal {
                return Ok(true);
            }
            let ok = match in_class.get(&x) {
                Some(&yes) => yes,
                None => {
                    let yes = holds_triple(g, &mut check_memo, &[x, rdf_type, class], de)?;
                    map_reserve_one_charged(&mut in_class, emitter.work_held)?;
                    in_class.insert(x, yes);
                    yes
                }
            };
            if !ok {
                return Ok(true);
            }
            let mut hit_cap = false;
            scan_triples_emit(
                g,
                &mut memo1,
                Some(x),
                p1,
                None,
                0,
                de,
                emitter,
                poll,
                |t1, emitter, _| {
                    let go = feed_map_bucket(&mut anchors, [z0, t1[2]], x, not_literal, emitter)?;
                    if !go {
                        hit_cap = true;
                    }
                    Ok(go)
                },
            )?;
            Ok(!hit_cap)
        },
    )?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn eval_has_key_n_full(
    g: &Graph,
    rdf_type: u64,
    class: u64,
    props: &[u64],
    not_literal: bool,
    de: u32,
    emitter: &mut Emitter<'_>,
    poll: &mut Poll<'_>,
) -> anyhow::Result<()> {
    let mut memo0 = BaseMemo::new(g);
    let mut check_memo = BaseMemo::new(g);
    let mut anchors: FxHashMap<SmallVec<[u64; 4]>, BucketAnchor> = FxHashMap::default();
    let mut in_class: FxHashMap<u64, bool> = FxHashMap::default();
    let mut key_buf: SmallVec<[u64; 4]> = SmallVec::with_capacity(props.len());
    scan_triples_emit(
        g,
        &mut memo0,
        None,
        props[0],
        None,
        0,
        de,
        emitter,
        poll,
        |t0, emitter, poll| {
            let x = t0[0];
            if not_literal && emitter.terms.kind(x) == Kind::Literal {
                return Ok(true);
            }
            let ok = match in_class.get(&x) {
                Some(&yes) => yes,
                None => {
                    let yes = holds_triple(g, &mut check_memo, &[x, rdf_type, class], de)?;
                    map_reserve_one_charged(&mut in_class, emitter.work_held)?;
                    in_class.insert(x, yes);
                    yes
                }
            };
            if !ok {
                return Ok(true);
            }
            key_buf.clear();
            key_buf.push(t0[2]);
            let go = recurse_key_tuples(
                g,
                x,
                props,
                1,
                de,
                not_literal,
                &mut key_buf,
                &mut anchors,
                emitter,
                poll,
            )?;
            Ok(go)
        },
    )?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn recurse_key_tuples(
    g: &Graph,
    x: u64,
    props: &[u64],
    idx: usize,
    de: u32,
    not_literal: bool,
    key_buf: &mut SmallVec<[u64; 4]>,
    anchors: &mut FxHashMap<SmallVec<[u64; 4]>, BucketAnchor>,
    emitter: &mut Emitter<'_>,
    poll: &mut Poll<'_>,
) -> anyhow::Result<bool> {
    if idx == props.len() {
        if let Some(anchor) = anchors.get_mut(key_buf.as_slice()) {
            return anchor.feed(x, emitter);
        }
        map_reserve_one_charged(anchors, emitter.work_held)?;
        if key_buf.len() > 4 {
            emitter
                .work_held
                .try_grow(key_buf.len() * size_of::<u64>())?;
        }
        let anchor = BucketAnchor::new(x, emitter.terms, not_literal, emitter.work_held)?;
        anchors.insert(key_buf.clone(), anchor);
        return Ok(true);
    }
    let mut memo = BaseMemo::new(g);
    let mut go = true;
    scan_triples_emit(
        g,
        &mut memo,
        Some(x),
        props[idx],
        None,
        0,
        de,
        emitter,
        poll,
        |t, emitter, poll| {
            key_buf.push(t[2]);
            let cont = recurse_key_tuples(
                g,
                x,
                props,
                idx + 1,
                de,
                not_literal,
                key_buf,
                anchors,
                emitter,
                poll,
            )?;
            key_buf.pop();
            if !cont {
                go = false;
            }
            Ok(cont)
        },
    )?;
    Ok(go)
}

/// Small-delta multi-key evaluator: enumerate key tuples for `touched_x`, then for each
/// distinct tuple probe `(y, props[0], z_0)` and verify `(y, rdf:type, class)` and
/// `(y, props[i], z_i)` for `i >= 1`.
#[allow(clippy::too_many_arguments)]
fn eval_has_key_multi_delta(
    g: &Graph,
    rdf_type: u64,
    class: u64,
    props: &[u64],
    touched_x: &[u64],
    not_literal: bool,
    de: u32,
    emitter: &mut Emitter<'_>,
    poll: &mut Poll<'_>,
) -> anyhow::Result<()> {
    let mut tuples: FxHashSet<SmallVec<[u64; 4]>> = FxHashSet::default();
    let mut ordered_tuples: Vec<SmallVec<[u64; 4]>> = Vec::new();
    let mut buf: SmallVec<[u64; 4]> = SmallVec::with_capacity(props.len());
    for &x in touched_x {
        poll.tick()?;
        buf.clear();
        collect_subject_tuples(
            g,
            x,
            props,
            0,
            de,
            &mut buf,
            &mut tuples,
            &mut ordered_tuples,
            emitter.work_held,
            poll,
        )?;
    }
    drop(tuples);
    ordered_tuples.sort_unstable();
    let mut memo0 = BaseMemo::new(g);
    let mut check_memo = BaseMemo::new(g);
    for tuple in ordered_tuples {
        poll.tick()?;
        let mut anchor: Option<BucketAnchor> = None;
        let mut hit_cap = false;
        scan_triples_emit(
            g,
            &mut memo0,
            None,
            props[0],
            Some(tuple[0]),
            0,
            de,
            emitter,
            poll,
            |t, emitter, _| {
                let y = t[0];
                if !holds_triple(g, &mut check_memo, &[y, rdf_type, class], de)? {
                    return Ok(true);
                }
                for i in 1..props.len() {
                    if !holds_triple(g, &mut check_memo, &[y, props[i], tuple[i]], de)? {
                        return Ok(true);
                    }
                }
                let go = feed_single_bucket(&mut anchor, y, not_literal, emitter)?;
                if !go {
                    hit_cap = true;
                }
                Ok(go)
            },
        )?;
        if hit_cap {
            return Ok(());
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn collect_subject_tuples(
    g: &Graph,
    x: u64,
    props: &[u64],
    idx: usize,
    de: u32,
    buf: &mut SmallVec<[u64; 4]>,
    seen: &mut FxHashSet<SmallVec<[u64; 4]>>,
    out: &mut Vec<SmallVec<[u64; 4]>>,
    held: &mut Held,
    poll: &mut Poll<'_>,
) -> anyhow::Result<()> {
    if idx == props.len() {
        if !seen.contains(buf.as_slice()) {
            let t = buf.clone();
            if t.len() > 4 {
                held.try_grow(t.len() * size_of::<u64>() * 2)?;
            }
            set_insert_charged(seen, held, t.clone())?;
            push_charged(out, held, t)?;
        }
        return Ok(());
    }
    let mut memo = BaseMemo::new(g);
    scan_triples(
        g,
        &mut memo,
        Some(x),
        props[idx],
        None,
        0,
        de,
        held,
        poll,
        |t, held, poll| {
            buf.push(t[2]);
            collect_subject_tuples(g, x, props, idx + 1, de, buf, seen, out, held, poll)?;
            buf.pop();
            Ok(true)
        },
    )
}

// ====================================================== Rule shape matchers ===

#[inline]
fn var(s: Slot) -> Option<usize> {
    match s {
        Slot::Var(v) => Some(v),
        _ => None,
    }
}

fn is_not_equal_vars(b: &CBuiltin, x: usize, y: usize) -> bool {
    b.kind == BuiltinKind::NotEqual
        && b.args.len() == 2
        && ((b.args[0] == Slot::Var(x) && b.args[1] == Slot::Var(y))
            || (b.args[0] == Slot::Var(y) && b.args[1] == Slot::Var(x)))
}

fn match_same_as_head(r: &CRule, same_as: u64) -> Option<(usize, usize)> {
    let [CHead::Triple(hs, Slot::Const(hp), ho)] = r.head.as_slice() else {
        return None;
    };
    if *hp != same_as {
        return None;
    }
    let (y1, y2) = (var(*hs)?, var(*ho)?);
    (y1 != y2).then_some((y1, y2))
}

/// Check that `r.builtins` consists exclusively of `notEqual(y1, y2)` and optionally
/// symmetric `notLiteral(y1)` + `notLiteral(y2)`. Returns `Some(not_literal)`.
fn match_ne_and_opt_not_literal(r: &CRule, y1: usize, y2: usize) -> Option<bool> {
    let mut has_ne = false;
    let mut nl1 = false;
    let mut nl2 = false;
    for b in &r.builtins {
        if is_not_equal_vars(b, y1, y2) {
            has_ne = true;
        } else if b.kind == BuiltinKind::NotLiteral && b.args.as_slice() == [Slot::Var(y1)] {
            nl1 = true;
        } else if b.kind == BuiltinKind::NotLiteral && b.args.as_slice() == [Slot::Var(y2)] {
            nl2 = true;
        } else {
            return None;
        }
    }
    (has_ne && nl1 == nl2).then_some(nl1)
}

/// Check that `r.builtins` consists exclusively of `equal(n, const)`, `notEqual(y1, y2)`,
/// and optionally symmetric `notLiteral(y1)` + `notLiteral(y2)`.
fn match_eq_const_ne_and_opt_not_literal(
    r: &CRule,
    n_var: usize,
    y1: usize,
    y2: usize,
) -> Option<(u64, bool)> {
    let mut one_const = None;
    let mut has_ne = false;
    let mut nl1 = false;
    let mut nl2 = false;
    for b in &r.builtins {
        if is_not_equal_vars(b, y1, y2) {
            has_ne = true;
        } else if b.kind == BuiltinKind::NotLiteral && b.args.as_slice() == [Slot::Var(y1)] {
            nl1 = true;
        } else if b.kind == BuiltinKind::NotLiteral && b.args.as_slice() == [Slot::Var(y2)] {
            nl2 = true;
        } else if b.kind == BuiltinKind::Equal && b.args.len() == 2 {
            let c = match (b.args[0], b.args[1]) {
                (Slot::Var(v), Slot::Const(c)) if v == n_var => Some(c),
                (Slot::Const(c), Slot::Var(v)) if v == n_var => Some(c),
                _ => None,
            }?;
            one_const = Some(c);
        } else {
            return None;
        }
    }
    let one_const = one_const?;
    (has_ne && nl1 == nl2).then_some((one_const, nl1))
}

fn all_distinct(vars: &[usize]) -> bool {
    for i in 0..vars.len() {
        for j in (i + 1)..vars.len() {
            if vars[i] == vars[j] {
                return false;
            }
        }
    }
    true
}

/// Check that `rules` contain both `eq-sym` and `eq-trans` over `same_as`.
fn has_same_as_sym_and_trans(rules: &[CRule], same_as: u64) -> bool {
    let mut has_sym = false;
    let mut has_trans = false;
    for r in rules {
        if is_eq_sym(r, same_as) {
            has_sym = true;
        } else if is_eq_trans(r, same_as) {
            has_trans = true;
        }
    }
    has_sym && has_trans
}

fn is_eq_sym(r: &CRule, same_as: u64) -> bool {
    let [CHead::Triple(hs, Slot::Const(hp), ho)] = r.head.as_slice() else {
        return false;
    };
    if *hp != same_as || r.nvars != 2 {
        return false;
    }
    let [a] = r.atoms.as_slice() else {
        return false;
    };
    let (Some(x), Some(y)) = (var(a.s), var(a.o)) else {
        return false;
    };
    if x == y || a.p != Slot::Const(same_as) || *hs != Slot::Var(y) || *ho != Slot::Var(x) {
        return false;
    }
    match r.builtins.as_slice() {
        [] => true,
        [b] => is_not_equal_vars(b, x, y),
        _ => false,
    }
}

fn is_eq_trans(r: &CRule, same_as: u64) -> bool {
    let [CHead::Triple(hs, Slot::Const(hp), ho)] = r.head.as_slice() else {
        return false;
    };
    if *hp != same_as || r.nvars != 3 {
        return false;
    }
    let (Some(x), Some(z)) = (var(*hs), var(*ho)) else {
        return false;
    };
    if x == z {
        return false;
    }
    let [a, b] = r.atoms.as_slice() else {
        return false;
    };
    if a.p != Slot::Const(same_as) || b.p != Slot::Const(same_as) {
        return false;
    }
    let chain = |u: &Atom, v: &Atom| -> bool {
        let (Some(s1), Some(o1), Some(s2), Some(o2)) = (var(u.s), var(u.o), var(v.s), var(v.o))
        else {
            return false;
        };
        s1 == x && o2 == z && o1 == s2 && o1 != x && o1 != z
    };
    if !chain(a, b) && !chain(b, a) {
        return false;
    }
    match r.builtins.as_slice() {
        [] => true,
        [bi] => is_not_equal_vars(bi, x, z),
        _ => false,
    }
}

/// `[prp-fp: (?p rdf:type owl:FunctionalProperty), (?x ?p ?y1), [notLiteral(?y1)],
///           (?x ?p ?y2), [notLiteral(?y2)], notEqual(?y1, ?y2) -> (?y1 owl:sameAs ?y2)]`
fn match_prp_fp(r: &CRule, v: &Vocab) -> Option<bool> {
    if r.atoms.len() != 3 || r.nvars != 4 {
        return None;
    }
    let (y1, y2) = match_same_as_head(r, v.same_as)?;
    let not_literal = match_ne_and_opt_not_literal(r, y1, y2)?;
    let mut p = None;
    let mut x1 = None;
    let mut x2 = None;
    for a in &r.atoms {
        if a.p == Slot::Const(v.rdf_type) && a.o == Slot::Const(v.owl_fp) {
            p = Some(var(a.s)?);
        } else if a.o == Slot::Var(y1) {
            x1 = Some((var(a.s)?, var(a.p)?));
        } else if a.o == Slot::Var(y2) {
            x2 = Some((var(a.s)?, var(a.p)?));
        } else {
            return None;
        }
    }
    let (p, (s1, p1), (s2, p2)) = (p?, x1?, x2?);
    (p == p1 && p == p2 && s1 == s2 && all_distinct(&[p, s1, y1, y2])).then_some(not_literal)
}

/// `[prp-ifp: (?p rdf:type owl:InverseFunctionalProperty), (?x1 ?p ?y), (?x2 ?p ?y),
///            notEqual(?x1, ?x2) -> (?x1 owl:sameAs ?x2)]`
fn match_prp_ifp(r: &CRule, v: &Vocab) -> Option<bool> {
    if r.atoms.len() != 3 || r.nvars != 4 {
        return None;
    }
    let (x1, x2) = match_same_as_head(r, v.same_as)?;
    let not_literal = match_ne_and_opt_not_literal(r, x1, x2)?;
    let mut p = None;
    let mut y1 = None;
    let mut y2 = None;
    for a in &r.atoms {
        if a.p == Slot::Const(v.rdf_type) && a.o == Slot::Const(v.owl_ifp) {
            p = Some(var(a.s)?);
        } else if a.s == Slot::Var(x1) {
            y1 = Some((var(a.p)?, var(a.o)?));
        } else if a.s == Slot::Var(x2) {
            y2 = Some((var(a.p)?, var(a.o)?));
        } else {
            return None;
        }
    }
    let (p, (p1, o1), (p2, o2)) = (p?, y1?, y2?);
    (p == p1 && p == p2 && o1 == o2 && all_distinct(&[p, o1, x1, x2])).then_some(not_literal)
}

/// `[cls-maxc2: (?x owl:maxCardinality ?n), equal(?n, 1), (?x owl:onProperty ?p),
///              (?u rdf:type ?x), (?u ?p ?y1), [notLiteral(?y1)], (?u ?p ?y2),
///              [notLiteral(?y2)], notEqual(?y1, ?y2) -> (?y1 owl:sameAs ?y2)]`
fn match_cls_maxc2(r: &CRule, v: &Vocab) -> Option<(u64, bool)> {
    if r.atoms.len() != 5 || r.nvars != 6 {
        return None;
    }
    let (y1, y2) = match_same_as_head(r, v.same_as)?;
    let mut card = None;
    let mut on_p = None;
    let mut ty = None;
    let mut e1 = None;
    let mut e2 = None;
    for a in &r.atoms {
        if a.p == Slot::Const(v.owl_max_card) {
            card = Some((var(a.s)?, var(a.o)?));
        } else if a.p == Slot::Const(v.owl_on_property) {
            on_p = Some((var(a.s)?, var(a.o)?));
        } else if a.p == Slot::Const(v.rdf_type) {
            ty = Some((var(a.s)?, var(a.o)?));
        } else if a.o == Slot::Var(y1) {
            e1 = Some((var(a.s)?, var(a.p)?));
        } else if a.o == Slot::Var(y2) {
            e2 = Some((var(a.s)?, var(a.p)?));
        } else {
            return None;
        }
    }
    let ((rx, n), (rx2, p), (u, rx3), (u1, p1), (u2, p2)) = (card?, on_p?, ty?, e1?, e2?);
    if rx != rx2 || rx != rx3 || u != u1 || u != u2 || p != p1 || p != p2 {
        return None;
    }
    if !all_distinct(&[rx, n, p, u, y1, y2]) {
        return None;
    }
    match_eq_const_ne_and_opt_not_literal(r, n, y1, y2)
}

/// `[cls-maxqc3: (?x owl:maxQualifiedCardinality ?n), equal(?n, 1), (?x owl:onProperty ?p),
///               (?x owl:onClass ?c), (?u rdf:type ?x), (?u ?p ?y1), (?y1 rdf:type ?c),
///               (?u ?p ?y2), (?y2 rdf:type ?c), notEqual(?y1, ?y2) -> (?y1 owl:sameAs ?y2)]`
fn match_cls_maxqc3(r: &CRule, v: &Vocab) -> Option<(u64, bool)> {
    if r.atoms.len() != 8 || r.nvars != 7 {
        return None;
    }
    let (y1, y2) = match_same_as_head(r, v.same_as)?;
    let mut card = None;
    let mut on_p = None;
    let mut on_c = None;
    let mut ty_u = None;
    let mut ty_y1 = None;
    let mut ty_y2 = None;
    let mut e1 = None;
    let mut e2 = None;
    for a in &r.atoms {
        if a.p == Slot::Const(v.owl_max_qcard) {
            card = Some((var(a.s)?, var(a.o)?));
        } else if a.p == Slot::Const(v.owl_on_property) {
            on_p = Some((var(a.s)?, var(a.o)?));
        } else if a.p == Slot::Const(v.owl_on_class) {
            on_c = Some((var(a.s)?, var(a.o)?));
        } else if a.p == Slot::Const(v.rdf_type) {
            let (s, o) = (var(a.s)?, var(a.o)?);
            if s == y1 {
                ty_y1 = Some(o);
            } else if s == y2 {
                ty_y2 = Some(o);
            } else {
                ty_u = Some((s, o));
            }
        } else if a.o == Slot::Var(y1) {
            e1 = Some((var(a.s)?, var(a.p)?));
        } else if a.o == Slot::Var(y2) {
            e2 = Some((var(a.s)?, var(a.p)?));
        } else {
            return None;
        }
    }
    let ((rx, n), (rx2, p), (rx3, c), (u, rx4), c1, c2, (u1, p1), (u2, p2)) =
        (card?, on_p?, on_c?, ty_u?, ty_y1?, ty_y2?, e1?, e2?);
    if rx != rx2
        || rx != rx3
        || rx != rx4
        || c != c1
        || c != c2
        || u != u1
        || u != u2
        || p != p1
        || p != p2
    {
        return None;
    }
    if !all_distinct(&[rx, n, p, c, u, y1, y2]) {
        return None;
    }
    match_eq_const_ne_and_opt_not_literal(r, n, y1, y2)
}

/// `[cls-maxqc4: (?x owl:maxQualifiedCardinality ?n), equal(?n, 1), (?x owl:onProperty ?p),
///               (?x owl:onClass owl:Thing), (?u rdf:type ?x), (?u ?p ?y1), [notLiteral],
///               (?u ?p ?y2), [notLiteral], notEqual(?y1, ?y2) -> (?y1 owl:sameAs ?y2)]`
fn match_cls_maxqc4(r: &CRule, v: &Vocab) -> Option<(u64, bool)> {
    if r.atoms.len() != 6 || r.nvars != 6 {
        return None;
    }
    let (y1, y2) = match_same_as_head(r, v.same_as)?;
    let mut card = None;
    let mut on_p = None;
    let mut on_thing = None;
    let mut ty = None;
    let mut e1 = None;
    let mut e2 = None;
    for a in &r.atoms {
        if a.p == Slot::Const(v.owl_max_qcard) {
            card = Some((var(a.s)?, var(a.o)?));
        } else if a.p == Slot::Const(v.owl_on_property) {
            on_p = Some((var(a.s)?, var(a.o)?));
        } else if a.p == Slot::Const(v.owl_on_class) && a.o == Slot::Const(v.owl_thing) {
            on_thing = Some(var(a.s)?);
        } else if a.p == Slot::Const(v.rdf_type) {
            ty = Some((var(a.s)?, var(a.o)?));
        } else if a.o == Slot::Var(y1) {
            e1 = Some((var(a.s)?, var(a.p)?));
        } else if a.o == Slot::Var(y2) {
            e2 = Some((var(a.s)?, var(a.p)?));
        } else {
            return None;
        }
    }
    let ((rx, n), (rx2, p), rx3, (u, rx4), (u1, p1), (u2, p2)) =
        (card?, on_p?, on_thing?, ty?, e1?, e2?);
    if rx != rx2 || rx != rx3 || rx != rx4 || u != u1 || u != u2 || p != p1 || p != p2 {
        return None;
    }
    if !all_distinct(&[rx, n, p, u, y1, y2]) {
        return None;
    }
    match_eq_const_ne_and_opt_not_literal(r, n, y1, y2)
}

/// `[prp-key-1: (?c owl:hasKey ?l), (?l rdf:first ?p), (?l rdf:rest rdf:nil),
///              (?x rdf:type ?c), (?x ?p ?z), (?y rdf:type ?c), (?y ?p ?z),
///              notEqual(?x, ?y) -> (?x owl:sameAs ?y)]`
fn match_prp_key_1(r: &CRule, v: &Vocab) -> Option<bool> {
    if r.atoms.len() != 7 || r.nvars != 6 {
        return None;
    }
    let (x, y) = match_same_as_head(r, v.same_as)?;
    let not_literal = match_ne_and_opt_not_literal(r, x, y)?;
    let mut has_key = None;
    let mut first = None;
    let mut rest_nil = None;
    let mut tx = None;
    let mut ty = None;
    let mut ex = None;
    let mut ey = None;
    for a in &r.atoms {
        if a.p == Slot::Const(v.owl_has_key) {
            has_key = Some((var(a.s)?, var(a.o)?));
        } else if a.p == Slot::Const(v.rdf_first) {
            first = Some((var(a.s)?, var(a.o)?));
        } else if a.p == Slot::Const(v.rdf_rest) && a.o == Slot::Const(v.rdf_nil) {
            rest_nil = Some(var(a.s)?);
        } else if a.p == Slot::Const(v.rdf_type) && a.s == Slot::Var(x) {
            tx = Some(var(a.o)?);
        } else if a.p == Slot::Const(v.rdf_type) && a.s == Slot::Var(y) {
            ty = Some(var(a.o)?);
        } else if a.s == Slot::Var(x) {
            ex = Some((var(a.p)?, var(a.o)?));
        } else if a.s == Slot::Var(y) {
            ey = Some((var(a.p)?, var(a.o)?));
        } else {
            return None;
        }
    }
    let ((c, l), (l2, p), l3, cx, cy, (px, zx), (py, zy)) =
        (has_key?, first?, rest_nil?, tx?, ty?, ex?, ey?);
    if c != cx || c != cy || l != l2 || l != l3 || p != px || p != py || zx != zy {
        return None;
    }
    all_distinct(&[c, l, p, x, y, zx]).then_some(not_literal)
}

/// `[prp-key-2: (?c owl:hasKey ?l), (?l rdf:first ?p1), (?l rdf:rest ?r), (?r rdf:first ?p2),
///              (?r rdf:rest rdf:nil), (?x rdf:type ?c), (?x ?p1 ?z1), (?x ?p2 ?z2),
///              (?y rdf:type ?c), (?y ?p1 ?z1), (?y ?p2 ?z2), notEqual(?x, ?y)
///              -> (?x owl:sameAs ?y)]`
fn match_prp_key_2(r: &CRule, v: &Vocab) -> Option<bool> {
    if r.atoms.len() != 11 || r.nvars != 9 {
        return None;
    }
    let (x, y) = match_same_as_head(r, v.same_as)?;
    let not_literal = match_ne_and_opt_not_literal(r, x, y)?;
    let mut has_key = None;
    let mut firsts = Vec::with_capacity(2);
    let mut rest_var = None;
    let mut rest_nil = None;
    let mut tx = None;
    let mut ty = None;
    let mut ex = Vec::with_capacity(2);
    let mut ey = Vec::with_capacity(2);
    for a in &r.atoms {
        if a.p == Slot::Const(v.owl_has_key) {
            has_key = Some((var(a.s)?, var(a.o)?));
        } else if a.p == Slot::Const(v.rdf_first) {
            firsts.push((var(a.s)?, var(a.o)?));
        } else if a.p == Slot::Const(v.rdf_rest) {
            if a.o == Slot::Const(v.rdf_nil) {
                rest_nil = Some(var(a.s)?);
            } else {
                rest_var = Some((var(a.s)?, var(a.o)?));
            }
        } else if a.p == Slot::Const(v.rdf_type) && a.s == Slot::Var(x) {
            tx = Some(var(a.o)?);
        } else if a.p == Slot::Const(v.rdf_type) && a.s == Slot::Var(y) {
            ty = Some(var(a.o)?);
        } else if a.s == Slot::Var(x) {
            ex.push((var(a.p)?, var(a.o)?));
        } else if a.s == Slot::Var(y) {
            ey.push((var(a.p)?, var(a.o)?));
        } else {
            return None;
        }
    }
    if firsts.len() != 2 || ex.len() != 2 || ey.len() != 2 {
        return None;
    }
    let ((c, l), (rl, r_cell), r_nil, cx, cy) = (has_key?, rest_var?, rest_nil?, tx?, ty?);
    if c != cx || c != cy || l != rl || r_cell != r_nil {
        return None;
    }
    let p1 = firsts.iter().find(|&&(cell, _)| cell == l)?.1;
    let p2 = firsts.iter().find(|&&(cell, _)| cell == r_cell)?.1;
    let z1x = ex.iter().find(|&&(p, _)| p == p1)?.1;
    let z2x = ex.iter().find(|&&(p, _)| p == p2)?.1;
    let z1y = ey.iter().find(|&&(p, _)| p == p1)?.1;
    let z2y = ey.iter().find(|&&(p, _)| p == p2)?.1;
    if z1x != z1y || z2x != z2y {
        return None;
    }
    all_distinct(&[c, l, r_cell, p1, p2, x, y, z1x, z2x]).then_some(not_literal)
}

/// Structurally match the lowered `prp-key-cell` / `prp-key-rest` / `prp-key-first` /
/// `prp-key-next` / `prp-key` rule family and verify `keyAgree` is private to it.
fn match_prp_key_multi(rules: &[CRule], v: &Vocab) -> Option<MultiKeyRules> {
    let nil_rel = crate::ir::lower::NIL;
    // 1. Find `prp-key-cell: (?c owl:hasKey ?l) -> keyCell(?l)` -> (key_cell_pred).
    let mut key_cell_pred = None;
    for r in rules {
        if r.atoms.len() == 1
            && r.builtins.is_empty()
            && r.head.len() == 1
            && r.atoms[0].p == Slot::Const(v.owl_has_key)
            && let Some(l) = var(r.atoms[0].o)
            && let CHead::Triple(Slot::Var(hs), Slot::Const(kc), Slot::Const(ho)) = r.head[0]
            && hs == l
            && ho == nil_rel
            && crate::ir::lower::is_key(kc)
        {
            key_cell_pred = Some(kc);
            break;
        }
    }
    let kc = key_cell_pred?;
    // Verify `prp-key-rest: keyCell(?c), (?c rdf:rest ?r) -> keyCell(?r)` exists.
    let has_rest = rules.iter().any(|r| {
        r.atoms.len() == 2
            && r.builtins.is_empty()
            && r.head.len() == 1
            && matches!(r.head[0], CHead::Triple(Slot::Var(_), Slot::Const(p), Slot::Const(o)) if p == kc && o == nil_rel)
            && r.atoms.iter().any(|a| a.p == Slot::Const(kc) && a.o == Slot::Const(nil_rel))
            && r.atoms.iter().any(|a| a.p == Slot::Const(v.rdf_rest))
    });
    if !has_rest {
        return None;
    }

    // 2. Find `prp-key: keyCell(?c), (?c rdf:rest rdf:nil), keyAgree(?x, ?y, ?c),
    //    notEqual(?x, ?y) -> (?x owl:sameAs ?y)` -> (ri_key, key_agree_pred).
    let mut found_key = None;
    for (ri, r) in rules.iter().enumerate() {
        if let Some(ka) = match_prp_key_final(r, v, kc, nil_rel) {
            if found_key.is_some() {
                return None;
            }
            found_key = Some((ri, ka));
        }
    }
    let (ri_key, ka) = found_key?;

    // 3. Find `prp-key-first` and `prp-key-next` using `kc` and `ka`.
    let mut ri_first = None;
    let mut ri_next = None;
    for (ri, r) in rules.iter().enumerate() {
        if ri == ri_key {
            continue;
        }
        if match_prp_key_first_rule(r, v, ka) {
            if ri_first.is_some() {
                return None;
            }
            ri_first = Some(ri);
        } else if match_prp_key_next_rule(r, v, kc, nil_rel, ka) {
            if ri_next.is_some() {
                return None;
            }
            ri_next = Some(ri);
        }
    }
    let (ri_first, ri_next) = (ri_first?, ri_next?);

    // 4. Verify NO OTHER rule in `rules` reads or writes `ka` (so `keyAgree` is 100%
    //    private to these 3 rules).
    for (ri, r) in rules.iter().enumerate() {
        if ri == ri_first || ri == ri_next || ri == ri_key {
            continue;
        }
        let touches_ka = r.atoms.iter().any(|a| a.p == Slot::Const(ka))
            || r.head
                .iter()
                .any(|h| matches!(h, CHead::Triple(_, Slot::Const(p), _) if *p == ka))
            || r.builtins.iter().any(|b| b.args.contains(&Slot::Const(ka)));
        if touches_ka {
            return None;
        }
    }

    Some(MultiKeyRules {
        ri_first,
        ri_next,
        ri_key,
        key_agree_pred: ka,
    })
}

fn match_prp_key_final(r: &CRule, v: &Vocab, kc: u64, nil_rel: u64) -> Option<u64> {
    if r.atoms.len() != 3 || r.builtins.len() != 2 {
        return None;
    }
    let (x, y) = match_same_as_head(r, v.same_as)?;
    let mut c_cell = None;
    let mut c_nil = None;
    let mut ka_atom = None;
    for a in &r.atoms {
        if a.p == Slot::Const(kc) && a.o == Slot::Const(nil_rel) {
            c_cell = Some(var(a.s)?);
        } else if a.p == Slot::Const(v.rdf_rest) && a.o == Slot::Const(v.rdf_nil) {
            c_nil = Some(var(a.s)?);
        } else if let Slot::Const(ka) = a.p
            && crate::ir::lower::is_key(ka)
            && a.s == Slot::Var(x)
        {
            ka_atom = Some((ka, var(a.o)?));
        } else {
            return None;
        }
    }
    let (c, c2, (ka, h)) = (c_cell?, c_nil?, ka_atom?);
    if c != c2 {
        return None;
    }
    let mut has_ne = false;
    let mut has_tail = false;
    for b in &r.builtins {
        if is_not_equal_vars(b, x, y) {
            has_ne = true;
        } else if b.kind == BuiltinKind::RelTail
            && b.args.as_slice() == [Slot::Var(h), Slot::Const(ka), Slot::Var(y), Slot::Var(c)]
        {
            has_tail = true;
        } else {
            return None;
        }
    }
    (has_ne && has_tail && all_distinct(&[c, x, y, h])).then_some(ka)
}

fn match_prp_key_first_rule(r: &CRule, v: &Vocab, ka: u64) -> bool {
    // 12 atoms: hasKey, first(l,p1), rest(l,r), first(r,p2), rest(r,r2), first(r2,p3),
    // type(x,c), (x p1 z1), (x p2 z2), type(y,c), (y p1 z1), (y p2 z2)
    if r.atoms.len() != 12 || r.builtins.len() != 2 || r.head.len() != 1 {
        return false;
    }
    let CHead::Triple(Slot::Var(x), Slot::Const(hp), Slot::Var(h)) = r.head[0] else {
        return false;
    };
    if hp != ka {
        return false;
    }
    let Some((y, r_cell)) = r.builtins.iter().find_map(|b| {
        if b.kind == BuiltinKind::RelTuple
            && b.args.len() == 4
            && b.args[0] == Slot::Var(h)
            && b.args[1] == Slot::Const(ka)
        {
            Some((var(b.args[2])?, var(b.args[3])?))
        } else {
            None
        }
    }) else {
        return false;
    };
    if !r.builtins.iter().any(|b| is_not_equal_vars(b, x, y)) {
        return false;
    }
    let mut has_key = None;
    let mut firsts = Vec::with_capacity(3);
    let mut rests = Vec::with_capacity(2);
    let mut tx = None;
    let mut ty = None;
    let mut ex = Vec::with_capacity(2);
    let mut ey = Vec::with_capacity(2);
    for a in &r.atoms {
        let Some((s, o)) = var(a.s).zip(var(a.o)) else {
            return false;
        };
        if a.p == Slot::Const(v.owl_has_key) {
            has_key = Some((s, o));
        } else if a.p == Slot::Const(v.rdf_first) {
            firsts.push((s, o));
        } else if a.p == Slot::Const(v.rdf_rest) {
            rests.push((s, o));
        } else if a.p == Slot::Const(v.rdf_type) && s == x {
            tx = Some(o);
        } else if a.p == Slot::Const(v.rdf_type) && s == y {
            ty = Some(o);
        } else if s == x {
            let Some(p) = var(a.p) else { return false };
            ex.push((p, o));
        } else if s == y {
            let Some(p) = var(a.p) else { return false };
            ey.push((p, o));
        } else {
            return false;
        }
    }
    let (Some((c, l)), Some(cx), Some(cy)) = (has_key, tx, ty) else {
        return false;
    };
    if c != cx || c != cy || firsts.len() != 3 || rests.len() != 2 || ex.len() != 2 || ey.len() != 2
    {
        return false;
    }
    let Some(&(_, r1)) = rests.iter().find(|&&(a, _)| a == l) else {
        return false;
    };
    if r1 != r_cell {
        return false;
    }
    let Some(&(_, r2)) = rests.iter().find(|&&(a, _)| a == r_cell) else {
        return false;
    };
    let Some(&(_, p1)) = firsts.iter().find(|&&(a, _)| a == l) else {
        return false;
    };
    let Some(&(_, p2)) = firsts.iter().find(|&&(a, _)| a == r_cell) else {
        return false;
    };
    let Some(&(_, p3)) = firsts.iter().find(|&&(a, _)| a == r2) else {
        return false;
    };
    let Some(&(_, z1x)) = ex.iter().find(|&&(p, _)| p == p1) else {
        return false;
    };
    let Some(&(_, z2x)) = ex.iter().find(|&&(p, _)| p == p2) else {
        return false;
    };
    let Some(&(_, z1y)) = ey.iter().find(|&&(p, _)| p == p1) else {
        return false;
    };
    let Some(&(_, z2y)) = ey.iter().find(|&&(p, _)| p == p2) else {
        return false;
    };
    z1x == z1y && z2x == z2y && all_distinct(&[c, l, r_cell, r2, p1, p2, p3, x, y, z1x, z2x, h])
}

fn match_prp_key_next_rule(r: &CRule, v: &Vocab, kc: u64, nil_rel: u64, ka: u64) -> bool {
    // 6 atoms: keyCell(?c), (?c rdf:rest ?r), (?r rdf:first ?p), keyAgree(?x, ?y, ?c),
    // (?x ?p ?z), (?y ?p ?z) -> keyAgree(?x, ?y, ?r)
    if r.atoms.len() != 6 || r.builtins.len() != 2 || r.head.len() != 1 {
        return false;
    }
    let CHead::Triple(Slot::Var(x), Slot::Const(hp), Slot::Var(h_out)) = r.head[0] else {
        return false;
    };
    if hp != ka {
        return false;
    }
    let Some((y, r_cell)) = r.builtins.iter().find_map(|b| {
        if b.kind == BuiltinKind::RelTuple
            && b.args.len() == 4
            && b.args[0] == Slot::Var(h_out)
            && b.args[1] == Slot::Const(ka)
        {
            Some((var(b.args[2])?, var(b.args[3])?))
        } else {
            None
        }
    }) else {
        return false;
    };
    let Some((h_in, c_cell)) = r.builtins.iter().find_map(|b| {
        if b.kind == BuiltinKind::RelTail
            && b.args.len() == 4
            && b.args[1] == Slot::Const(ka)
            && b.args[2] == Slot::Var(y)
        {
            Some((var(b.args[0])?, var(b.args[3])?))
        } else {
            None
        }
    }) else {
        return false;
    };
    let mut kc_var = None;
    let mut rest_edge = None;
    let mut first_edge = None;
    let mut ka_in = None;
    let mut ex = None;
    let mut ey = None;
    for a in &r.atoms {
        if a.p == Slot::Const(kc) && a.o == Slot::Const(nil_rel) {
            kc_var = var(a.s);
        } else if a.p == Slot::Const(v.rdf_rest) {
            rest_edge = var(a.s).zip(var(a.o));
        } else if a.p == Slot::Const(v.rdf_first) {
            first_edge = var(a.s).zip(var(a.o));
        } else if a.p == Slot::Const(ka) && a.s == Slot::Var(x) && a.o == Slot::Var(h_in) {
            ka_in = Some(());
        } else if a.s == Slot::Var(x) {
            ex = var(a.p).zip(var(a.o));
        } else if a.s == Slot::Var(y) {
            ey = var(a.p).zip(var(a.o));
        } else {
            return false;
        }
    }
    let (Some(kcv), Some((rs, ro)), Some((fs, p)), Some(()), Some((px, zx)), Some((py, zy))) =
        (kc_var, rest_edge, first_edge, ka_in, ex, ey)
    else {
        return false;
    };
    kcv == c_cell
        && rs == c_cell
        && ro == r_cell
        && fs == r_cell
        && px == p
        && py == p
        && zx == zy
        && all_distinct(&[c_cell, r_cell, p, x, y, zx, h_in, h_out])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::budget::WorkingWarnings;
    use oxrdf::vocab::xsd;
    use oxrdf::{Literal, NamedNode};
    use sparkles_core::store::{Store, StoreOptions};

    fn owl_rl_rules(terms: &Terms) -> Vec<CRule> {
        let parsed = crate::parser::parse_rules(crate::OWL_RL_RULES).unwrap();
        let mut warnings = WorkingWarnings::new(&terms.budget());
        let compiled =
            super::super::frontend::compile(&parsed, terms, &mut warnings, false).unwrap();
        let lowered = compiled.program.lower(&terms.budget()).unwrap();
        lowered.strata.into_iter().next().unwrap()
    }

    #[test]
    fn detects_all_owl_rl_equality_rules_and_respects_guards() {
        let store = Store::in_memory(StoreOptions::default());
        let terms = Terms::new(store.snapshot());
        let rules = owl_rl_rules(&terms);

        // 1. Compressed full run: all 6 families + 3+ multi-key rules replaced.
        let plan = SpanningEqualityPlan::detect(&rules, &terms, true, false)
            .unwrap()
            .expect("owl-rl must admit spanning equality plan");
        assert_eq!(plan.prp_fp.len(), 1);
        assert_eq!(plan.prp_ifp.len(), 1);
        assert_eq!(plan.cls_maxc2.len(), 1);
        assert_eq!(plan.cls_maxqc3.len(), 1);
        assert_eq!(plan.cls_maxqc4.len(), 1);
        assert_eq!(plan.prp_key_1.len(), 1);
        assert_eq!(plan.prp_key_2.len(), 1);
        assert!(plan.prp_key_multi.is_some());
        assert!(plan.key_agree_refresh.is_none());
        let replaced_names: Vec<&str> = rules
            .iter()
            .enumerate()
            .filter(|(i, _)| plan.replaces(*i))
            .map(|(_, r)| r.name.as_str())
            .collect();
        for expected in [
            "prp-fp",
            "prp-ifp",
            "cls-maxc2",
            "cls-maxqc3",
            "cls-maxqc4",
            "prp-key-1",
            "prp-key-2",
            "prp-key-first",
            "prp-key-next",
            "prp-key",
        ] {
            assert!(
                replaced_names.contains(&expected),
                "missing replaced rule {expected}; got {replaced_names:?}"
            );
        }

        // 2. Uncompressed incremental run (`has_start = true`): keeps `prp-key-first`/`next`/`prp-key`
        //    so `keyAgree` stays intact for warm-cache DRed, and records `key_agree_refresh`.
        let inc_plan = SpanningEqualityPlan::detect(&rules, &terms, false, true)
            .unwrap()
            .expect("incremental owl-rl must admit spanning equality plan");
        assert!(inc_plan.prp_key_multi.is_none());
        assert!(inc_plan.key_agree_refresh.is_some());
        assert!(!inc_plan.replaces(plan.prp_key_multi.unwrap().ri_first));
        assert!(inc_plan.replaces(plan.prp_fp[0].ri));
        assert!(inc_plan.replaces(plan.prp_key_1[0].ri));
        assert!(inc_plan.replaces(plan.prp_key_2[0].ri));

        // 3. Without `eq-trans` (and `same_as_compressed = false`), detection refuses cleanly.
        let no_trans: Vec<CRule> = owl_rl_rules(&terms)
            .into_iter()
            .filter(|r| r.name != "eq-trans")
            .collect();
        assert!(
            SpanningEqualityPlan::detect(&no_trans, &terms, false, false)
                .unwrap()
                .is_none(),
            "must refuse without eq-trans when uncompressed"
        );

        // 4. Without `eq-sym` (and `same_as_compressed = false`), detection refuses cleanly.
        let no_sym: Vec<CRule> = owl_rl_rules(&terms)
            .into_iter()
            .filter(|r| r.name != "eq-sym")
            .collect();
        assert!(
            SpanningEqualityPlan::detect(&no_sym, &terms, false, false)
                .unwrap()
                .is_none(),
            "must refuse without eq-sym when uncompressed"
        );
    }

    #[test]
    fn bucket_anchor_handles_literal_value_equality_exactly() {
        let store = Store::in_memory(StoreOptions::default());
        let terms = Terms::new(store.snapshot());
        let budget = Budget::unlimited();
        let g = Graph::default();
        let same_as = terms
            .id_for(&Term::NamedNode(NamedNode::new_unchecked(OWL_SAME_AS)))
            .unwrap();
        let lit_one = terms
            .id_for(&Term::Literal(Literal::new_typed_literal(
                "1",
                xsd::INTEGER,
            )))
            .unwrap();
        let lit_zero_one = terms
            .id_for(&Term::Literal(Literal::new_typed_literal(
                "01",
                xsd::INTEGER,
            )))
            .unwrap();
        let iri_a = terms
            .id_for(&Term::NamedNode(NamedNode::new_unchecked(
                "http://ex.org/a",
            )))
            .unwrap();
        assert_ne!(lit_one, lit_zero_one);

        // Case A: only value-equal literals -> 0 edges emitted (notEqual is false).
        let mut out = Vec::new();
        let mut out_held = Held::new(&budget);
        let mut seen = FxHashSet::default();
        let mut work_held = Held::new(&budget);
        {
            let mut emitter = Emitter {
                g: &g,
                terms: &terms,
                same_as,
                max_out: 100,
                out: &mut out,
                out_held: &mut out_held,
                seen: &mut seen,
                work_held: &mut work_held,
            };
            let mut anchor = None;
            assert!(feed_single_bucket(&mut anchor, lit_one, false, &mut emitter).unwrap());
            assert!(feed_single_bucket(&mut anchor, lit_zero_one, false, &mut emitter).unwrap());
        }
        assert!(out.is_empty(), "equal-value literals must emit no edges");

        // Case B: two value-equal literals plus a distinct IRI -> 2 edges connecting all 3.
        out.clear();
        seen.clear();
        {
            let mut emitter = Emitter {
                g: &g,
                terms: &terms,
                same_as,
                max_out: 100,
                out: &mut out,
                out_held: &mut out_held,
                seen: &mut seen,
                work_held: &mut work_held,
            };
            let mut anchor = None;
            assert!(feed_single_bucket(&mut anchor, lit_one, false, &mut emitter).unwrap());
            assert!(feed_single_bucket(&mut anchor, lit_zero_one, false, &mut emitter).unwrap());
            assert!(feed_single_bucket(&mut anchor, iri_a, false, &mut emitter).unwrap());
        }
        assert_eq!(out.len(), 2, "expected 2 spanning edges, got {out:?}");
        // Both literals must be connected to `iri_a` so symmetry+transitivity merges all 3.
        assert!(out.iter().all(|t| t[0] == iri_a || t[2] == iri_a));
        assert!(out.iter().any(|t| t[0] == lit_one || t[2] == lit_one));
        assert!(
            out.iter()
                .any(|t| t[0] == lit_zero_one || t[2] == lit_zero_one)
        );
    }

    #[test]
    fn spanning_work_emits_exactly_k_minus_one_edges_for_k_bucket() {
        let store = Store::in_memory(StoreOptions::default());
        let terms = Terms::new(store.snapshot());
        let rules = owl_rl_rules(&terms);
        let plan = SpanningEqualityPlan::detect(&rules, &terms, true, false)
            .unwrap()
            .unwrap();
        let rdf_type = terms
            .id_for(&Term::NamedNode(rdf::TYPE.into_owned()))
            .unwrap();
        let owl_fp = terms
            .id_for(&Term::NamedNode(NamedNode::new_unchecked(
                OWL_FUNCTIONAL_PROPERTY,
            )))
            .unwrap();
        let fp = terms
            .id_for(&Term::NamedNode(NamedNode::new_unchecked(
                "http://ex.org/fp",
            )))
            .unwrap();
        let hub = terms
            .id_for(&Term::NamedNode(NamedNode::new_unchecked(
                "http://ex.org/hub",
            )))
            .unwrap();
        let mut g = Graph::default();
        let mut facts = vec![[fp, rdf_type, owl_fp]];
        let k = 100usize;
        let mut vals = Vec::with_capacity(k);
        for i in 0..k {
            let v = terms
                .id_for(&Term::NamedNode(NamedNode::new_unchecked(format!(
                    "http://ex.org/v{i}"
                ))))
                .unwrap();
            vals.push(v);
            facts.push([hub, fp, v]);
        }
        g.add_batch(facts);

        let limits = Limits {
            max_iterations: 16,
            max_inferred: 100_000,
            cancel: None,
            deadline: None,
            progress: None,
            budget: Budget::unlimited(),
            closures: true,
            magic: None,
            sampled_planning: false,
            relations: crate::engine::RelationRows::Bounded,
            chase_mode: crate::ChaseMode::Restricted,
        };
        let (items, _held) = plan
            .plan_iteration(&g, &terms, true, 0, g.len(), &limits)
            .unwrap();
        assert_eq!(items.len(), 1);
        let abort = AtomicBool::new(false);
        let (out, _out_held, err) = items[0].execute(
            &g,
            &terms,
            &rules[items[0].ri].name,
            &abort,
            None,
            None,
            100_000,
            &limits.budget,
        );
        assert!(err.is_none());
        assert_eq!(
            out.len(),
            k - 1,
            "spanning star for {k} values must emit exactly {} edges (not {})",
            k - 1,
            k * (k - 1)
        );
        // Every emitted edge connects two distinct members of `vals` anchored at `vals[0]`.
        let val_set: FxHashSet<u64> = vals.iter().copied().collect();
        for t in &out {
            assert_eq!(t[1], plan.vocab.same_as);
            assert_ne!(t[0], t[2]);
            assert!(val_set.contains(&t[0]) && val_set.contains(&t[2]));
        }
    }
}

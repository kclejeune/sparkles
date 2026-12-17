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
use crate::facts::{BaseCursor, Memo};
use crate::graph::{Graph, Triple};
use crate::terms::{Kind, Terms};
use crate::tier::CandsCursor;
use oxrdf::Term;
use oxrdf::vocab::{rdf, rdfs};
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use sparkles_core::sparql::value::Value;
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
                    poll.tick()?;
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
                    poll.tick()?;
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
            'keys: for (class, props, orig_len) in keys {
                let mut changed = schema_delta || type_delta;
                for &p in &props {
                    poll.tick()?;
                    if g.count_p(p, 0, de) == 0 {
                        continue 'keys;
                    }
                    changed = changed || g.count_p(p, ds, de) > 0;
                }
                if !changed {
                    continue;
                }
                let mut emit_key = |ri: usize, not_literal: bool| -> anyhow::Result<()> {
                    if props.len() > 4 {
                        held.try_grow(std::mem::size_of_val(props.as_slice()))?;
                    }
                    let mut copy = SmallVec::with_capacity(props.len());
                    for &p in &props {
                        poll.tick()?;
                        copy.push(p);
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
                                props: copy,
                                not_literal,
                                full: schema_delta,
                            },
                        },
                    )?;
                    Ok(())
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
        if self.ticks.is_multiple_of(32) {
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

    /// The raw scan and its visitor run in turn. Borrow the same counter
    /// for both, including nested scans and rows filtered out by the store.
    fn scan(
        &mut self,
        s: Option<u64>,
        p: u64,
        o: Option<u64>,
        poll: &mut Poll<'_>,
        mut visit: impl FnMut(Triple, &mut Poll<'_>) -> anyhow::Result<bool>,
    ) -> anyhow::Result<bool> {
        let Some(base) = self.g.base() else {
            return Ok(true);
        };
        let poll = std::cell::RefCell::new(poll);
        let mut error = None;
        let complete = base.for_each_with_poll(
            &mut self.memo,
            s,
            Some(p),
            o,
            || poll.borrow_mut().tick(),
            |t| {
                if !self.g.base_triple_visible(&t) {
                    return true;
                }
                match visit(t, &mut poll.borrow_mut()) {
                    Ok(keep_going) => keep_going,
                    Err(e) => {
                        error = Some(e);
                        false
                    }
                }
            },
        )?;
        match error {
            Some(e) => Err(e),
            None => Ok(complete),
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

fn smallvec_push_charged<A: smallvec::Array>(
    v: &mut SmallVec<A>,
    held: &mut Held,
    val: A::Item,
) -> Result<(), BudgetFailure> {
    if v.len() == v.capacity() {
        let old_heap = if v.spilled() {
            v.capacity() * size_of::<A::Item>()
        } else {
            0
        };
        let next = (v.capacity() * 2).max(16);
        let next_bytes = next * size_of::<A::Item>();
        held.try_grow(next_bytes)?;
        v.reserve_exact(next - v.len());
        if old_heap > 0 {
            held.shrink(old_heap);
        }
        let actual_heap = if v.spilled() {
            v.capacity() * size_of::<A::Item>()
        } else {
            0
        };
        if actual_heap > next_bytes {
            held.try_grow(actual_heap - next_bytes)?;
        } else if next_bytes > actual_heap {
            held.shrink(next_bytes - actual_heap);
        }
    }
    v.push(val);
    Ok(())
}

fn drop_charged_vec<T>(v: Vec<T>, held: &mut Held) {
    let bytes = v.capacity() * size_of::<T>();
    drop(v);
    if bytes > 0 {
        held.shrink(bytes);
    }
}

/// Sort and compact fixed-size keys without allocating a second buffer.
fn sort_and_dedup_polled<T: Copy + Ord>(v: &mut Vec<T>, poll: &mut Poll<'_>) -> anyhow::Result<()> {
    if v.len() < 2 {
        return Ok(());
    }
    sparkles_budget::sort_checked_by(
        v,
        || Ok::<_, anyhow::Error>(()),
        |a, b| {
            poll.tick()?;
            Ok(a.cmp(b))
        },
    )?;
    let mut write = 1usize;
    for read in 1..v.len() {
        poll.tick()?;
        if v[read] != v[write - 1] {
            v[write] = v[read];
            write += 1;
        }
    }
    v.truncate(write);
    Ok(())
}

/// Both schema and delta tuple ordering can compare arbitrarily long common
/// prefixes. Charge a tick even for a comparison that ends at the first word.
fn compare_key(a: &[u64], b: &[u64], poll: &mut Poll<'_>) -> anyhow::Result<std::cmp::Ordering> {
    for (x, y) in a.iter().zip(b) {
        poll.tick()?;
        if x != y {
            return Ok(x.cmp(y));
        }
    }
    Ok(a.len().cmp(&b.len()))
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
        let old_bytes = table_bytes(cap, size_of::<T>());
        let next_bytes = table_bytes(to, size_of::<T>());
        held.try_grow(next_bytes)?;
        set.reserve(1);
        // Release only the freed old table; keep `next_bytes` continuously held for the
        // live replacement table, then reconcile any capacity delta in place.
        held.shrink(old_bytes);
        let actual_bytes = table_bytes(set.capacity(), size_of::<T>());
        if actual_bytes > next_bytes {
            held.try_grow(actual_bytes - next_bytes)?;
        } else if next_bytes > actual_bytes {
            held.shrink(next_bytes - actual_bytes);
        }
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
        let old_bytes = table_bytes(cap, size_of::<(K, V)>());
        let next_bytes = table_bytes(to, size_of::<(K, V)>());
        held.try_grow(next_bytes)?;
        map.reserve(1);
        // Release only the freed old table; keep `next_bytes` continuously held for the
        // live replacement table, then reconcile any capacity delta in place.
        held.shrink(old_bytes);
        let actual_bytes = table_bytes(map.capacity(), size_of::<(K, V)>());
        if actual_bytes > next_bytes {
            held.try_grow(actual_bytes - next_bytes)?;
        } else if next_bytes > actual_bytes {
            held.shrink(next_bytes - actual_bytes);
        }
    }
    Ok(())
}

/// Scan all visible triples matching `(s, Some(p), o)` in `[lo, hi)`, base tier first
/// (in deterministic sorted order) and then derived tier (in ascending row ID order).
/// Polls cancellation/deadlines every 32 triples and pre-charges any derived-tier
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
    if g.reads_base(lo, hi) && !memo.scan(s, p, o, poll, |t, poll| f(t, held, poll))? {
        return Ok(());
    }
    let mut err = None;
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
            Ok(keep_going) => keep_going,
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
    if g.reads_base(lo, hi) && !memo.scan(s, p, o, poll, |t, poll| f(t, emitter, poll))? {
        return Ok(());
    }
    let mut err = None;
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
            Ok(keep_going) => keep_going,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NumKind {
    NonNumeric,
    Exact,
    Float,
}

fn literal_num_kind(terms: &Terms, id: u64) -> NumKind {
    match terms.value(id) {
        Some(
            Value::Integer(_) | Value::BigInteger(_) | Value::Decimal(_) | Value::BigDecimal(_),
        ) => NumKind::Exact,
        Some(Value::Float(_) | Value::Double(_)) => NumKind::Float,
        _ => NumKind::NonNumeric,
    }
}

/// Extra state attached to a [`BucketAnchor`] only when the anchor term itself is a
/// literal (possible only for rules without `notLiteral` on generalized RDF graphs).
///
/// Under `eq-sym` + `notEqual`-guarded `eq-trans`:
/// - A 2-value-class bipartite literal bucket (such as `{"1"^^xsd:integer,
///   "01"^^xsd:integer, "2"^^xsd:integer, "02"^^xsd:integer}`) derives zero additional
///   edges from transitivity because every 2-hop path starts and ends in the same value
///   class. We therefore keep `same_first` and `same_alt` while only two value classes
///   have been seen and emit every cross-value pair directly.
/// - Once a third pairwise value-distinct anchor (`third`) arrives and `same_value` is
///   transitive on the bucket, transitivity closes the full cross-value clique from O(1)
///   edges per member.
/// - XPath numeric promotion (`num_cmp`) makes `same_value` non-transitive only when a
///   bucket mixes exact numerics (`xsd:integer`/`xsd:decimal`, including derived/big
///   variants) with IEEE floats/doubles (`xsd:float`/`xsd:double`) and has neither a
///   non-literal nor a 3-anchor triangle of non-numeric literals (`non_numeric_triangle`).
///   While a numeric literal has entered a literal-only bucket without
///   `non_numeric_triangle`, `members` retains seen members during Phase 2; if the
///   opposite numeric family arrives, the bucket switches to direct `all_pairs` emission
///   for the new and all subsequent arrivals so no cross-value edge is ever missed.
struct LiteralAnchor {
    alt: Option<u64>,
    third: Option<u64>,
    non_numeric_triangle: bool,
    has_exact: bool,
    has_float: bool,
    all_pairs: bool,
    same_first: Vec<u64>,
    same_alt: Vec<u64>,
    members: Vec<u64>,
}

fn release_literal_anchor(lit: LiteralAnchor, work_held: &mut Held) {
    let LiteralAnchor {
        same_first,
        same_alt,
        members,
        ..
    } = lit;
    drop_charged_vec(same_first, work_held);
    drop_charged_vec(same_alt, work_held);
    drop_charged_vec(members, work_held);
    work_held.shrink(size_of::<LiteralAnchor>());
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
            let nk = literal_num_kind(terms, y);
            Some(Box::new(LiteralAnchor {
                alt: None,
                third: None,
                non_numeric_triangle: false,
                has_exact: nk == NumKind::Exact,
                has_float: nk == NumKind::Float,
                all_pairs: false,
                same_first: Vec::new(),
                same_alt: Vec::new(),
                members: Vec::new(),
            }))
        } else {
            None
        };
        Ok(Self { first: y, lit })
    }

    /// Release all heap scratch buffers (`same_first`, `same_alt`, `members`) and
    /// `Box<LiteralAnchor>` charges held by this bucket back into `work_held`.
    fn release(self, work_held: &mut Held) {
        if let Some(lit) = self.lit {
            release_literal_anchor(*lit, work_held);
        }
    }

    /// Feed a candidate member `y` into this bucket, emitting grounded spanning edges
    /// sufficient for `eq-sym` + `eq-trans` (including `notEqual`-guarded transitivity
    /// over value-equal and non-transitive numeric literal buckets) to derive the exact
    /// all-pairs closure.
    fn feed(
        &mut self,
        y: u64,
        emitter: &mut Emitter<'_>,
        poll: &mut Poll<'_>,
    ) -> anyhow::Result<bool> {
        if y == self.first {
            return Ok(true);
        }
        let Some(lit) = self.lit.as_mut() else {
            return emitter.emit_edge(self.first, y);
        };

        // Any non-literal arrival promotes `y` to a universal non-literal anchor: every
        // past literal is reachable from `y` via 1-2 hops with non-literal endpoint `y`
        // (which `notEqual` never blocks), and every future member connects directly to `y`.
        if emitter.terms.kind(y) != Kind::Literal {
            let lit = self.lit.take().expect("checked above");
            let mut ok = true;
            let mut emit_res: anyhow::Result<()> = Ok(());
            if lit.all_pairs {
                // In mixed-numeric `all_pairs` mode a prior literal may be `same_value`
                // with every other prior literal and thus have zero edges; connect `y`
                // directly to every recorded member (which includes `self.first`).
                for &m in &lit.members {
                    if let Err(e) = poll.tick() {
                        emit_res = Err(e);
                        break;
                    }
                    match emitter.emit_edge(y, m) {
                        Ok(true) => {}
                        Ok(false) => {
                            ok = false;
                            break;
                        }
                        Err(e) => {
                            emit_res = Err(e);
                            break;
                        }
                    }
                }
            } else {
                match emitter.emit_edge(self.first, y) {
                    Ok(v) => ok = v,
                    Err(e) => emit_res = Err(e),
                }
                if emit_res.is_ok() && ok && lit.alt.is_none() {
                    for &d in &lit.same_first {
                        if let Err(e) = poll.tick() {
                            emit_res = Err(e);
                            break;
                        }
                        match emitter.emit_edge(y, d) {
                            Ok(true) => {}
                            Ok(false) => {
                                ok = false;
                                break;
                            }
                            Err(e) => {
                                emit_res = Err(e);
                                break;
                            }
                        }
                    }
                }
            }
            release_literal_anchor(*lit, emitter.work_held);
            emit_res?;
            self.first = y;
            return Ok(ok);
        }

        // Fast path: 3 pairwise value-distinct non-numeric anchors form a universal
        // triangle even if mixed exact/float numerics arrive later, because every numeric
        // literal is `!same_value` with all three anchors.
        if lit.non_numeric_triangle {
            let alt = lit.alt.expect("non-numeric triangle has alt");
            let third = lit.third.expect("non-numeric triangle has third");
            if y == alt || y == third {
                return Ok(true);
            }
            if !same_value(emitter.terms, self.first, y) {
                return emitter.emit_edge(self.first, y);
            }
            if !same_value(emitter.terms, alt, y) {
                return emitter.emit_edge(alt, y);
            }
            if !same_value(emitter.terms, third, y) {
                return emitter.emit_edge(third, y);
            }
            return Ok(true);
        }

        // Direct all-pairs mode (active only for literal-only buckets that mixed exact
        // and float/double numerics without a non-numeric triangle).
        if lit.all_pairs {
            for &m in &lit.members {
                poll.tick()?;
                if m == y {
                    return Ok(true);
                }
            }
            for &m in &lit.members {
                poll.tick()?;
                if !same_value(emitter.terms, m, y) && !emitter.emit_edge(m, y)? {
                    return Ok(false);
                }
            }
            push_charged(&mut lit.members, emitter.work_held, y)?;
            return Ok(true);
        }

        // Track numeric family presence; mixing exact numerics (`xsd:integer`/`xsd:decimal`)
        // with IEEE floats/doubles (`xsd:float`/`xsd:double`) makes XPath `same_value`
        // non-transitive, so transition this bucket into exact per-bucket `all_pairs` mode.
        match literal_num_kind(emitter.terms, y) {
            NumKind::Exact => lit.has_exact = true,
            NumKind::Float => lit.has_float = true,
            NumKind::NonNumeric => {}
        }
        if lit.has_exact && lit.has_float {
            if lit.third.is_none() {
                lit.members = std::mem::take(&mut lit.same_first);
                push_charged(&mut lit.members, emitter.work_held, self.first)?;
                if let Some(alt) = lit.alt {
                    push_charged(&mut lit.members, emitter.work_held, alt)?;
                }
                for &e in &lit.same_alt {
                    poll.tick()?;
                    push_charged(&mut lit.members, emitter.work_held, e)?;
                }
                drop_charged_vec(std::mem::take(&mut lit.same_alt), emitter.work_held);
            } else {
                sort_and_dedup_polled(&mut lit.members, poll)?;
            }
            lit.all_pairs = true;
            // All cross-value pairs strictly among prior `lit.members` were already closed
            // under transitive `same_value` before the opposite numeric family arrived;
            // emit every cross-value edge between `y` and prior members directly now.
            for &m in &lit.members {
                poll.tick()?;
                if !same_value(emitter.terms, m, y) && !emitter.emit_edge(m, y)? {
                    return Ok(false);
                }
            }
            push_charged(&mut lit.members, emitter.work_held, y)?;
            return Ok(true);
        }

        // From here on `!(lit.has_exact && lit.has_float)`, so `same_value` is strictly
        // transitive across all members seen so far (including `y`).

        // Phase 0: only one value class seen so far (`alt == None`).
        let Some(alt) = lit.alt else {
            if !same_value(emitter.terms, self.first, y) {
                if !emitter.emit_edge(self.first, y)? {
                    return Ok(false);
                }
                lit.alt = Some(y);
                for &d in &lit.same_first {
                    poll.tick()?;
                    if !same_value(emitter.terms, y, d) && !emitter.emit_edge(y, d)? {
                        return Ok(false);
                    }
                }
                return Ok(true);
            }
            for &d in &lit.same_first {
                poll.tick()?;
                if d == y {
                    return Ok(true);
                }
            }
            push_charged(&mut lit.same_first, emitter.work_held, y)?;
            return Ok(true);
        };

        if y == alt {
            return Ok(true);
        }

        // Phase 2 (transitive, numeric-capable): 3+ pairwise value-distinct anchors form
        // a triangle, so one edge per new literal closes every cross-value pair while
        // `lit.members` retains prior members in case the opposite numeric family arrives.
        if let Some(third) = lit.third {
            if y == third {
                return Ok(true);
            }
            let ok = if !same_value(emitter.terms, self.first, y) {
                emitter.emit_edge(self.first, y)?
            } else if !same_value(emitter.terms, alt, y) {
                emitter.emit_edge(alt, y)?
            } else if !same_value(emitter.terms, third, y) {
                emitter.emit_edge(third, y)?
            } else {
                true
            };
            if !ok {
                return Ok(false);
            }
            push_charged(&mut lit.members, emitter.work_held, y)?;
            return Ok(true);
        }

        // Phase 1: two value classes seen so far (`first` + `same_first`, `alt` + `same_alt`).
        let sv1 = same_value(emitter.terms, self.first, y);
        let sv2 = same_value(emitter.terms, alt, y);
        if !sv1 && !sv2 {
            if !emitter.emit_edge(self.first, y)? {
                return Ok(false);
            }
            lit.third = Some(y);
            if !lit.has_exact && !lit.has_float {
                lit.non_numeric_triangle = true;
                drop_charged_vec(std::mem::take(&mut lit.same_first), emitter.work_held);
                drop_charged_vec(std::mem::take(&mut lit.same_alt), emitter.work_held);
            } else {
                lit.members = std::mem::take(&mut lit.same_first);
                push_charged(&mut lit.members, emitter.work_held, self.first)?;
                push_charged(&mut lit.members, emitter.work_held, alt)?;
                push_charged(&mut lit.members, emitter.work_held, y)?;
                for &e in &lit.same_alt {
                    poll.tick()?;
                    push_charged(&mut lit.members, emitter.work_held, e)?;
                }
                drop_charged_vec(std::mem::take(&mut lit.same_alt), emitter.work_held);
            }
            return Ok(true);
        }
        if sv1 && !sv2 {
            for &d in &lit.same_first {
                poll.tick()?;
                if d == y {
                    return Ok(true);
                }
            }
            if !emitter.emit_edge(alt, y)? {
                return Ok(false);
            }
            for &e in &lit.same_alt {
                poll.tick()?;
                if !same_value(emitter.terms, y, e) && !emitter.emit_edge(y, e)? {
                    return Ok(false);
                }
            }
            push_charged(&mut lit.same_first, emitter.work_held, y)?;
            return Ok(true);
        }
        if !sv1 && sv2 {
            for &e in &lit.same_alt {
                poll.tick()?;
                if e == y {
                    return Ok(true);
                }
            }
            if !emitter.emit_edge(self.first, y)? {
                return Ok(false);
            }
            for &d in &lit.same_first {
                poll.tick()?;
                if !same_value(emitter.terms, d, y) && !emitter.emit_edge(d, y)? {
                    return Ok(false);
                }
            }
            push_charged(&mut lit.same_alt, emitter.work_held, y)?;
            return Ok(true);
        }
        // Unreachable under transitive `same_value` because `!same_value(first, alt)`.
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
    poll: &mut Poll<'_>,
) -> anyhow::Result<bool> {
    if not_literal && emitter.terms.kind(member) == Kind::Literal {
        return Ok(true);
    }
    if let Some(anchor) = anchors.get_mut(&key) {
        return anchor.feed(member, emitter, poll);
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
    poll: &mut Poll<'_>,
) -> anyhow::Result<bool> {
    if not_literal && emitter.terms.kind(member) == Kind::Literal {
        return Ok(true);
    }
    match anchor {
        Some(a) => a.feed(member, emitter, poll),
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
    sort_and_dedup_polled(&mut heads, poll)?;

    let max_len = if want_multi {
        usize::MAX
    } else if want_2 {
        2
    } else {
        usize::from(want_1)
    };
    let mut out = Vec::new();
    // Keep only cells on this path active. A shared tail must be visited again
    // when another first/rest combination reaches it.
    let mut scratch = Held::new(held.budget());
    let mut active = FxHashSet::default();
    let mut stack: Vec<KeyCell> = Vec::new();
    let mut props: SmallVec<[u64; 8]> = SmallVec::new();
    for (class, head) in heads {
        let mut descend = Some(head);
        loop {
            poll.tick()?;
            if let Some(cell) = descend.take()
                && props.len() < max_len
                && !active.contains(&cell)
                && let Some(frame) = key_cell(g, vocab, cell, de, &mut memo, &mut scratch, poll)?
            {
                set_insert_charged(&mut active, &mut scratch, cell)?;
                smallvec_push_charged(&mut props, &mut scratch, frame.firsts[0])?;
                push_charged(&mut stack, &mut scratch, frame)?;
            }
            let Some(frame) = stack.last_mut() else {
                break;
            };
            if frame.rest == frame.rests.len() {
                frame.rest = 0;
                frame.first += 1;
                if frame.first == frame.firsts.len() {
                    let done = stack.pop().unwrap();
                    active.remove(&done.cell);
                    props.pop();
                    drop_charged_vec(done.firsts, &mut scratch);
                    drop_charged_vec(done.rests, &mut scratch);
                    continue;
                }
                *props.last_mut().unwrap() = frame.firsts[frame.first];
            }
            let next = frame.rests[frame.rest];
            frame.rest += 1;
            if next != vocab.rdf_nil {
                descend = Some(next);
                continue;
            }
            // The rule depends on path length before repeated properties collapse.
            let len = props.len();
            let wanted = match len {
                1 => want_1,
                2 => want_2,
                _ => want_multi,
            };
            if wanted {
                let key: SmallVec<[u64; 4]> = if len > 4 {
                    held.try_grow(len * size_of::<u64>())?;
                    let mut values = Vec::with_capacity(len);
                    for &property in &props {
                        poll.tick()?;
                        values.push(property);
                    }
                    sort_and_dedup_polled(&mut values, poll)?;
                    SmallVec::from_vec(values)
                } else {
                    let mut values = SmallVec::from_slice(&props);
                    values.sort_unstable();
                    values.dedup();
                    values
                };
                push_charged(&mut out, held, (class, key, len))?;
            }
        }
    }
    // Every comparison polls, including the final scan for duplicates.
    let mut compare = |a: &KeySchema, b: &KeySchema| -> anyhow::Result<std::cmp::Ordering> {
        poll.tick()?;
        if a.0 != b.0 {
            return Ok(a.0.cmp(&b.0));
        }
        Ok(compare_key(&a.1, &b.1, poll)?.then_with(|| a.2.cmp(&b.2)))
    };
    sparkles_budget::sort_checked_by(&mut out, || Ok(()), &mut compare)?;
    let mut write = 0;
    for read in 0..out.len() {
        if write == 0 || !compare(&out[write - 1], &out[read])?.is_eq() {
            out.swap(write, read);
            write += 1;
        } else if out[read].1.spilled() {
            let duplicate = std::mem::take(&mut out[read].1);
            drop_charged_vec(duplicate.into_vec(), held);
        }
    }
    out.truncate(write);
    Ok(out)
}

struct KeyCell {
    cell: u64,
    firsts: Vec<u64>,
    rests: Vec<u64>,
    first: usize,
    rest: usize,
}

fn key_cell(
    g: &Graph,
    vocab: &Vocab,
    cell: u64,
    de: u32,
    memo: &mut BaseMemo<'_>,
    held: &mut Held,
    poll: &mut Poll<'_>,
) -> anyhow::Result<Option<KeyCell>> {
    let mut firsts: Vec<u64> = Vec::new();
    scan_triples(
        g,
        memo,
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
        drop_charged_vec(firsts, held);
        return Ok(None);
    }
    sort_and_dedup_polled(&mut firsts, poll)?;

    let mut rests: Vec<u64> = Vec::new();
    scan_triples(
        g,
        memo,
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
        drop_charged_vec(rests, held);
        drop_charged_vec(firsts, held);
        return Ok(None);
    }
    sort_and_dedup_polled(&mut rests, poll)?;
    Ok(Some(KeyCell {
        cell,
        firsts,
        rests,
        first: 0,
        rest: 0,
    }))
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
                let res = scan_triples_emit(
                    g,
                    &mut memo,
                    Some(x),
                    prop,
                    None,
                    0,
                    de,
                    emitter,
                    poll,
                    |t, emitter, poll| {
                        let go = feed_single_bucket(&mut anchor, t[2], not_literal, emitter, poll)?;
                        if !go {
                            hit_cap = true;
                        }
                        Ok(go)
                    },
                );
                if let Some(a) = anchor {
                    a.release(emitter.work_held);
                }
                res?;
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
        |t, emitter, poll| feed_map_bucket(&mut anchors, t[0], t[2], not_literal, emitter, poll),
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
                let res = scan_triples_emit(
                    g,
                    &mut memo,
                    None,
                    prop,
                    Some(y),
                    0,
                    de,
                    emitter,
                    poll,
                    |t, emitter, poll| {
                        let go = feed_single_bucket(&mut anchor, t[0], not_literal, emitter, poll)?;
                        if !go {
                            hit_cap = true;
                        }
                        Ok(go)
                    },
                );
                if let Some(a) = anchor {
                    a.release(emitter.work_held);
                }
                res?;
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
        |t, emitter, poll| feed_map_bucket(&mut anchors, t[2], t[0], not_literal, emitter, poll),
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
    let subject_in_restrictions =
        |u: u64, cm: &mut BaseMemo<'_>, poll: &mut Poll<'_>| -> anyhow::Result<bool> {
            for &r in restrictions {
                poll.tick()?;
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
                poll.tick()?;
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
                            |pt, held, poll| {
                                if subject_in_restrictions(pt[0], &mut check_memo, poll)? {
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
                |t, held, poll| {
                    if member_qualifies(t[2], terms, &mut check_memo)?
                        && subject_in_restrictions(t[0], &mut check_memo, poll)?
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
            let res = scan_triples_emit(
                g,
                &mut memo,
                Some(u),
                prop,
                None,
                0,
                de,
                emitter,
                poll,
                |t, emitter, poll| {
                    if !member_qualifies(t[2], emitter.terms, &mut check_memo)? {
                        return Ok(true);
                    }
                    let go = feed_single_bucket(&mut anchor, t[2], not_literal, emitter, poll)?;
                    if !go {
                        hit_cap = true;
                    }
                    Ok(go)
                },
            );
            if let Some(a) = anchor {
                a.release(emitter.work_held);
            }
            res?;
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
        |t, emitter, poll| {
            let u = t[0];
            let y = t[2];
            if !member_qualifies(y, emitter.terms, &mut check_memo)? {
                return Ok(true);
            }
            let in_r = match known_in.get(&u) {
                Some(&yes) => yes,
                None => {
                    let yes = subject_in_restrictions(u, &mut check_memo, poll)?;
                    map_reserve_one_charged(&mut known_in, emitter.work_held)?;
                    known_in.insert(u, yes);
                    yes
                }
            };
            if !in_r {
                return Ok(true);
            }
            feed_map_bucket(&mut anchors, u, y, not_literal, emitter, poll)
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
    if props.len() > 4 {
        emitter.work_held.try_grow(std::mem::size_of_val(props))?;
    }
    let mut ordered = SmallVec::<[u64; 4]>::with_capacity(props.len());
    for &property in props {
        poll.tick()?;
        ordered.push(property);
    }
    let rank = |p| (g.count_p(p, 0, de), p);
    sparkles_budget::sort_checked_by(
        &mut ordered,
        || Ok::<_, anyhow::Error>(()),
        |&a, &b| {
            poll.tick()?;
            Ok(rank(a).cmp(&rank(b)))
        },
    )?;
    if g.count_p(ordered[0], 0, de) == 0 {
        return Ok(());
    }

    if !full {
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
            poll.tick()?;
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
        sort_and_dedup_polled(&mut touched_x, poll)?;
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
        sort_and_dedup_polled(&mut touched_z, poll)?;
        if touched_z.len().saturating_mul(4) < g.count_p(prop, 0, de) {
            for z in touched_z {
                poll.tick()?;
                let mut anchor: Option<BucketAnchor> = None;
                let mut hit_cap = false;
                let res = scan_triples_emit(
                    g,
                    &mut memo,
                    None,
                    prop,
                    Some(z),
                    0,
                    de,
                    emitter,
                    poll,
                    |t, emitter, poll| {
                        if !holds_triple(g, &mut check_memo, &[t[0], rdf_type, class], de)? {
                            return Ok(true);
                        }
                        let go = feed_single_bucket(&mut anchor, t[0], not_literal, emitter, poll)?;
                        if !go {
                            hit_cap = true;
                        }
                        Ok(go)
                    },
                );
                if let Some(a) = anchor {
                    a.release(emitter.work_held);
                }
                res?;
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
        |t, emitter, poll| {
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
            feed_map_bucket(&mut anchors, z, x, not_literal, emitter, poll)
        },
    )?;
    Ok(())
}

/// A subject with several values per column can have exponentially many
/// tuples. Probe a column's (property, value) postings instead. A bounded
/// union covers every possible partner, including subjects whose other
/// columns will use the dense tuple path.
struct KeyProbe<'g> {
    values: BaseMemo<'g>,
    postings: BaseMemo<'g>,
    check: BaseMemo<'g>,
    rdf_type: u64,
    class: u64,
    de: u32,
    not_literal: bool,
}

enum KeyMatch {
    Dense,
    Done,
    Capped,
}

impl<'g> KeyProbe<'g> {
    fn new(g: &'g Graph, rdf_type: u64, class: u64, de: u32, not_literal: bool) -> Self {
        Self {
            values: BaseMemo::new(g),
            postings: BaseMemo::new(g),
            check: BaseMemo::new(g),
            rdf_type,
            class,
            de,
            not_literal,
        }
    }

    /// Process a full scan's subject once. Only dense subjects need to
    /// revisit this code for each further value of the first property.
    fn full_subject(
        &mut self,
        x: u64,
        props: &[u64],
        needs_tuple: &mut FxHashMap<u64, bool>,
        emitter: &mut Emitter<'_>,
        poll: &mut Poll<'_>,
    ) -> anyhow::Result<KeyMatch> {
        if let Some(&dense) = needs_tuple.get(&x) {
            return Ok(if dense {
                KeyMatch::Dense
            } else {
                KeyMatch::Done
            });
        }
        let result = if holds_triple(
            self.values.g,
            &mut self.check,
            &[x, self.rdf_type, self.class],
            self.de,
        )? {
            self.subject(x, props, emitter, poll)?
        } else {
            KeyMatch::Done
        };
        if !matches!(result, KeyMatch::Capped) {
            map_reserve_one_charged(needs_tuple, emitter.work_held)?;
            needs_tuple.insert(x, matches!(result, KeyMatch::Dense));
        }
        Ok(result)
    }

    fn subject(
        &mut self,
        x: u64,
        props: &[u64],
        emitter: &mut Emitter<'_>,
        poll: &mut Poll<'_>,
    ) -> anyhow::Result<KeyMatch> {
        let g = self.values.g;
        if self.not_literal && emitter.terms.kind(x) == Kind::Literal {
            return Ok(KeyMatch::Done);
        }
        // A single tuple already has a linear, spanning-bucket evaluator.
        let mut multi = false;
        for &p in props {
            poll.tick()?;
            let mut first = None;
            scan_triples(
                g,
                &mut self.values,
                Some(x),
                p,
                None,
                0,
                self.de,
                emitter.work_held,
                poll,
                |t, _, _| {
                    multi = *first.get_or_insert(t[2]) != t[2];
                    Ok(!multi)
                },
            )?;
            if first.is_none() {
                return Ok(KeyMatch::Done);
            }
            if multi {
                break;
            }
        }
        if !multi {
            return Ok(KeyMatch::Dense);
        }

        // Keep the probe on the stack. Abandon a dense posting before
        // emitting anything, so the original bucket evaluator can take over.
        const MAX_PEERS: usize = 8;
        for &seed in props {
            poll.tick()?;
            let mut peers = [0; MAX_PEERS];
            let mut count = 0;
            let mut dense = false;
            scan_triples(
                g,
                &mut self.values,
                Some(x),
                seed,
                None,
                0,
                self.de,
                emitter.work_held,
                poll,
                |value, held, poll| {
                    scan_triples(
                        g,
                        &mut self.postings,
                        None,
                        seed,
                        Some(value[2]),
                        0,
                        self.de,
                        held,
                        poll,
                        |t, _, _| {
                            let y = t[0];
                            if y != x && !peers[..count].contains(&y) {
                                if count == MAX_PEERS {
                                    dense = true;
                                    return Ok(false);
                                }
                                peers[count] = y;
                                count += 1;
                            }
                            Ok(true)
                        },
                    )?;
                    Ok(!dense)
                },
            )?;
            if dense {
                continue;
            }
            'candidate: for &y in &peers[..count] {
                poll.tick()?;
                if (self.not_literal && emitter.terms.kind(y) == Kind::Literal)
                    || same_value(emitter.terms, x, y)
                    || !holds_triple(g, &mut self.check, &[y, self.rdf_type, self.class], self.de)?
                {
                    continue;
                }
                // Join the actual graph terms, including dt-eq facts. Numeric
                // value equality is not a transitive key for a hash table.
                for &p in props {
                    poll.tick()?;
                    if p == seed {
                        continue;
                    }
                    let mut shared = false;
                    scan_triples(
                        g,
                        &mut self.values,
                        Some(x),
                        p,
                        None,
                        0,
                        self.de,
                        emitter.work_held,
                        poll,
                        |t, _, _| {
                            shared = holds_triple(g, &mut self.check, &[y, p, t[2]], self.de)?;
                            Ok(!shared)
                        },
                    )?;
                    if !shared {
                        continue 'candidate;
                    }
                }
                if !emitter.emit_edge(x, y)? {
                    return Ok(KeyMatch::Capped);
                }
            }
            return Ok(KeyMatch::Done);
        }
        Ok(KeyMatch::Dense)
    }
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
    let mut anchors: FxHashMap<[u64; 2], BucketAnchor> = FxHashMap::default();
    let mut needs_tuple: FxHashMap<u64, bool> = FxHashMap::default();
    let mut probe = KeyProbe::new(g, rdf_type, class, de, not_literal);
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
            match probe.full_subject(x, &[p0, p1], &mut needs_tuple, emitter, poll)? {
                KeyMatch::Dense => {}
                KeyMatch::Done => return Ok(true),
                KeyMatch::Capped => return Ok(false),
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
                |t1, emitter, poll| {
                    let go =
                        feed_map_bucket(&mut anchors, [z0, t1[2]], x, not_literal, emitter, poll)?;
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
    let mut anchors: FxHashMap<TupleId, BucketAnchor> = FxHashMap::default();
    let mut prefixes = FxHashMap::default();
    let mut needs_tuple: FxHashMap<u64, bool> = FxHashMap::default();
    let mut probe = KeyProbe::new(g, rdf_type, class, de, not_literal);
    let mut tuples = KeyTuples::new(g, props, de, emitter.work_held.budget())?;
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
            match probe.full_subject(x, props, &mut needs_tuple, emitter, poll)? {
                KeyMatch::Dense => {}
                KeyMatch::Done => return Ok(true),
                KeyMatch::Capped => return Ok(false),
            }
            tuples.visit(x, Some(t0[2]), poll, |key, poll| {
                let id = tuple_id(key, &mut prefixes, emitter.work_held, poll)?;
                if let Some(anchor) = anchors.get_mut(&id) {
                    return anchor.feed(x, emitter, poll);
                }
                map_reserve_one_charged(&mut anchors, emitter.work_held)?;
                let anchor = BucketAnchor::new(x, emitter.terms, not_literal, emitter.work_held)?;
                anchors.insert(id, anchor);
                Ok(true)
            })
        },
    )?;
    Ok(())
}

/// A suspended (subject, property, ?) scan. Keep only a small batch per
/// property, so a wide value set can still stop at the first capped bucket.
enum KeyCursor<'g> {
    Base {
        cursor: BaseCursor,
        batch: [Triple; 4],
        pending: std::ops::Range<usize>,
    },
    Derived(CandsCursor<'g>),
}

/// Depth-first Cartesian product in scan order, shared by full and delta keys.
/// The full scan already bound the first value. The delta scan binds all of them.
struct KeyTuples<'g> {
    memo: BaseMemo<'g>,
    props: &'g [u64],
    de: u32,
    key: SmallVec<[u64; 4]>,
    stack: SmallVec<[KeyCursor<'g>; 2]>,
    held: Held,
}

impl<'g> KeyTuples<'g> {
    fn new(
        g: &'g Graph,
        props: &'g [u64],
        de: u32,
        budget: &Arc<Budget>,
    ) -> Result<Self, BudgetFailure> {
        let mut held = Held::new(budget);
        if props.len() > 4 {
            held.try_grow(std::mem::size_of_val(props))?;
        }
        Ok(Self {
            memo: BaseMemo::new(g),
            props,
            de,
            key: SmallVec::with_capacity(props.len()),
            stack: SmallVec::new(),
            held,
        })
    }

    fn visit(
        &mut self,
        x: u64,
        first: Option<u64>,
        poll: &mut Poll<'_>,
        mut visit: impl FnMut(&SmallVec<[u64; 4]>, &mut Poll<'_>) -> anyhow::Result<bool>,
    ) -> anyhow::Result<bool> {
        let g = self.memo.g;
        self.key.clear();
        self.key.extend(first);
        let prefix = self.key.len();
        debug_assert!(self.stack.is_empty() && prefix < self.props.len());
        loop {
            poll.tick()?;
            // Descend only after the previous property supplied a value.
            if self.stack.len() + prefix == self.key.len() {
                let p = self.props[self.key.len()];
                if g.is_hidden(p) || g.equiv().is_some_and(|e| e.same_as_id() == p) {
                    // No tuple can satisfy this property.
                    self.clear_stack(poll)?;
                    return Ok(true);
                }
                let frame = if g.reads_base(0, self.de)
                    && let Some(base) = g.base()
                {
                    KeyCursor::Base {
                        cursor: base.cursor(Some(x), Some(p), None),
                        batch: [[0; 3]; 4],
                        pending: 0..0,
                    }
                } else {
                    self.derived(x, p)?
                };
                smallvec_push_charged(&mut self.stack, &mut self.held, frame)?;
            }
            let value = match self.stack.last_mut().unwrap() {
                KeyCursor::Base {
                    cursor,
                    batch,
                    pending,
                } => {
                    if std::ops::Range::is_empty(pending) {
                        let n = g.base().unwrap().next_batch_polled(
                            &mut self.memo.memo,
                            cursor,
                            || poll.tick(),
                            batch,
                            |t| g.base_triple_visible(t),
                        )?;
                        if n == 0 {
                            let frame = self.derived(x, self.props[self.key.len()])?;
                            *self.stack.last_mut().unwrap() = frame;
                            continue;
                        }
                        *pending = 0..n;
                    }
                    batch[pending.next().unwrap()][2]
                }
                KeyCursor::Derived(cursor) => {
                    let Some(row) = cursor.next() else {
                        self.pop_frame();
                        if self.stack.is_empty() {
                            return Ok(true);
                        }
                        self.key.pop();
                        continue;
                    };
                    if g.dead_rows() > 0 && !g.alive(row) {
                        continue;
                    }
                    g.triple(row)[2]
                }
            };
            self.key.push(value);
            if self.key.len() == self.props.len() {
                if !visit(&self.key, poll)? {
                    self.clear_stack(poll)?;
                    return Ok(false);
                }
                self.key.pop();
            }
        }
    }

    fn derived(&mut self, x: u64, p: u64) -> Result<KeyCursor<'g>, BudgetFailure> {
        let (cands, _) =
            self.memo
                .g
                .try_cands_charged(Some(x), Some(p), None, 0, self.de, &mut self.held)?;
        Ok(KeyCursor::Derived(cands.into_cursor()))
    }

    fn pop_frame(&mut self) {
        if let Some(KeyCursor::Derived(cursor)) = self.stack.pop() {
            let spill = cursor.spilled_bytes();
            drop(cursor);
            self.held.shrink(spill);
        }
    }

    fn clear_stack(&mut self, poll: &mut Poll<'_>) -> anyhow::Result<()> {
        while !self.stack.is_empty() {
            poll.tick()?;
            self.pop_frame();
        }
        Ok(())
    }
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
    let mut tuples = FxHashSet::default();
    let mut prefixes = FxHashMap::default();
    let mut ordered_tuples: Vec<SmallVec<[u64; 4]>> = Vec::new();
    let mut scan = KeyTuples::new(g, props, de, emitter.work_held.budget())?;
    let mut probe = KeyProbe::new(g, rdf_type, class, de, not_literal);
    for &x in touched_x {
        poll.tick()?;
        match probe.subject(x, props, emitter, poll)? {
            KeyMatch::Dense => {}
            KeyMatch::Done => continue,
            KeyMatch::Capped => return Ok(()),
        }
        scan.visit(x, None, poll, |key, poll| {
            record_subject_tuple(
                key,
                &mut prefixes,
                &mut tuples,
                &mut ordered_tuples,
                emitter.work_held,
                poll,
            )?;
            Ok(true)
        })?;
    }
    drop(scan);
    drop(tuples);
    drop(prefixes);
    sparkles_budget::sort_checked_by(
        &mut ordered_tuples,
        || Ok(()),
        |a, b| compare_key(a, b, poll),
    )?;
    let mut memo0 = BaseMemo::new(g);
    let mut check_memo = BaseMemo::new(g);
    for tuple in ordered_tuples {
        poll.tick()?;
        let mut anchor: Option<BucketAnchor> = None;
        let mut hit_cap = false;
        let res = scan_triples_emit(
            g,
            &mut memo0,
            None,
            props[0],
            Some(tuple[0]),
            0,
            de,
            emitter,
            poll,
            |t, emitter, poll| {
                let y = t[0];
                if !holds_triple(g, &mut check_memo, &[y, rdf_type, class], de)? {
                    return Ok(true);
                }
                for i in 1..props.len() {
                    poll.tick()?;
                    if !holds_triple(g, &mut check_memo, &[y, props[i], tuple[i]], de)? {
                        return Ok(true);
                    }
                }
                let go = feed_single_bucket(&mut anchor, y, not_literal, emitter, poll)?;
                if !go {
                    hit_cap = true;
                }
                Ok(go)
            },
        );
        if let Some(a) = anchor {
            a.release(emitter.work_held);
        }
        res?;
        if hit_cap {
            return Ok(());
        }
    }
    Ok(())
}

// Each evaluator handles one schema, so every tuple has the same width.
// Keep the last four words inline. Intern earlier blocks so a hash lookup
// (including equality on a hit) never walks an arbitrarily long key.
type TupleId = (usize, [u64; 4]);

fn tuple_id(
    mut words: &[u64],
    prefixes: &mut FxHashMap<TupleId, usize>,
    held: &mut Held,
    poll: &mut Poll<'_>,
) -> anyhow::Result<TupleId> {
    let mut prefix = 0;
    while words.len() > 4 {
        let mut block = [0; 4];
        for word in &mut block {
            poll.tick()?;
            *word = words[0];
            words = &words[1..];
        }
        let entry = (prefix, block);
        prefix = if let Some(&id) = prefixes.get(&entry) {
            id
        } else {
            map_reserve_one_charged(prefixes, held)?;
            let id = prefixes.len() + 1;
            prefixes.insert(entry, id);
            id
        };
    }
    let mut tail = [0; 4];
    for (slot, &word) in tail.iter_mut().zip(words) {
        poll.tick()?;
        *slot = word;
    }
    Ok((prefix, tail))
}

fn record_subject_tuple(
    buf: &[u64],
    prefixes: &mut FxHashMap<TupleId, usize>,
    seen: &mut FxHashSet<TupleId>,
    out: &mut Vec<SmallVec<[u64; 4]>>,
    held: &mut Held,
    poll: &mut Poll<'_>,
) -> anyhow::Result<()> {
    let id = tuple_id(buf, prefixes, held, poll)?;
    if set_insert_charged(seen, held, id)? {
        if buf.len() > 4 {
            held.try_grow(std::mem::size_of_val(buf))?;
        }
        let mut tuple = SmallVec::with_capacity(buf.len());
        for &word in buf {
            poll.tick()?;
            tuple.push(word);
        }
        push_charged(out, held, tuple)?;
    }
    Ok(())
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
            if let Some(prev) = one_const {
                if prev != c {
                    return None;
                }
            } else {
                one_const = Some(c);
            }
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
        let mut poll = Poll::new(None, None, None);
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
            assert!(
                feed_single_bucket(&mut anchor, lit_one, false, &mut emitter, &mut poll).unwrap()
            );
            assert!(
                feed_single_bucket(&mut anchor, lit_zero_one, false, &mut emitter, &mut poll)
                    .unwrap()
            );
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
            assert!(
                feed_single_bucket(&mut anchor, lit_one, false, &mut emitter, &mut poll).unwrap()
            );
            assert!(
                feed_single_bucket(&mut anchor, lit_zero_one, false, &mut emitter, &mut poll)
                    .unwrap()
            );
            assert!(
                feed_single_bucket(&mut anchor, iri_a, false, &mut emitter, &mut poll).unwrap()
            );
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

    #[test]
    fn bucket_anchor_handles_two_class_and_three_class_value_equal_literals() {
        let store = Store::in_memory(StoreOptions::default());
        let terms = Terms::new(store.snapshot());
        let budget = Budget::unlimited();
        let g = Graph::default();
        let same_as = terms
            .id_for(&Term::NamedNode(NamedNode::new_unchecked(OWL_SAME_AS)))
            .unwrap();
        let lit = |lex: &str| {
            terms
                .id_for(&Term::Literal(Literal::new_typed_literal(
                    lex,
                    xsd::INTEGER,
                )))
                .unwrap()
        };
        let l1 = lit("1");
        let l01 = lit("01");
        let l2 = lit("2");
        let l02 = lit("02");
        let l3 = lit("3");
        let l03 = lit("03");

        let canonical_pair = |a: u64, b: u64| if a < b { (a, b) } else { (b, a) };

        // Two value classes {1, 01} and {2, 02}: every arrival order must emit all 4
        // cross-value edges directly since `notEqual`-guarded `eq-trans` derives nothing
        // across a 2-class bipartite graph.
        let expected_2class: FxHashSet<(u64, u64)> = [
            canonical_pair(l1, l2),
            canonical_pair(l1, l02),
            canonical_pair(l01, l2),
            canonical_pair(l01, l02),
        ]
        .into_iter()
        .collect();
        for order in [
            [l1, l01, l2, l02],
            [l1, l2, l01, l02],
            [l1, l2, l02, l01],
            [l02, l01, l2, l1],
        ] {
            let mut out = Vec::new();
            let mut out_held = Held::new(&budget);
            let mut seen = FxHashSet::default();
            let mut work_held = Held::new(&budget);
            let mut poll = Poll::new(None, None, None);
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
                for v in order {
                    assert!(
                        feed_single_bucket(&mut anchor, v, false, &mut emitter, &mut poll).unwrap()
                    );
                }
            }
            let got: FxHashSet<(u64, u64)> =
                out.iter().map(|t| canonical_pair(t[0], t[2])).collect();
            assert_eq!(got, expected_2class, "failed for arrival order {order:?}");
        }

        // Three value classes {1, 2, 3, 01, 02, 03}: once `third` arrives, subsequent
        // members emit O(1) edge and `notEqual`-guarded transitivity recovers all 12
        // undirected cross-value pairs.
        let mut out = Vec::new();
        let mut out_held = Held::new(&budget);
        let mut seen = FxHashSet::default();
        let mut work_held = Held::new(&budget);
        let mut poll = Poll::new(None, None, None);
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
            for v in [l1, l2, l3, l01, l02, l03] {
                assert!(
                    feed_single_bucket(&mut anchor, v, false, &mut emitter, &mut poll).unwrap()
                );
            }
        }
        assert_eq!(out.len(), 5, "3+ class bucket must emit k-1 edges: {out:?}");
        // Close under `eq-sym` + `notEqual`-guarded `eq-trans` and verify all 12 pairs.
        let mut closed: FxHashSet<(u64, u64)> = FxHashSet::default();
        for t in &out {
            closed.insert((t[0], t[2]));
            closed.insert((t[2], t[0]));
        }
        loop {
            let cur: Vec<(u64, u64)> = closed.iter().copied().collect();
            let mut added = false;
            for &(x, y) in &cur {
                for &(y2, z) in &cur {
                    if y == y2 && !same_value(&terms, x, z) && closed.insert((x, z)) {
                        added = true;
                    }
                }
            }
            if !added {
                break;
            }
        }
        let all = [l1, l01, l2, l02, l3, l03];
        for &a in &all {
            for &b in &all {
                assert_eq!(
                    closed.contains(&(a, b)),
                    !same_value(&terms, a, b),
                    "mismatch for ({a}, {b})"
                );
            }
        }
    }

    #[test]
    fn bucket_anchor_handles_non_transitive_numeric_literals_in_every_order() {
        let store = Store::in_memory(StoreOptions::default());
        let terms = Terms::new(store.snapshot());
        let budget = Budget::unlimited();
        let g = Graph::default();
        let same_as = terms
            .id_for(&Term::NamedNode(NamedNode::new_unchecked(OWL_SAME_AS)))
            .unwrap();
        let typed = |lex: &str, dt| {
            terms
                .id_for(&Term::Literal(Literal::new_typed_literal(lex, dt)))
                .unwrap()
        };
        let lang = |lex: &str, tag: &str| {
            terms
                .id_for(&Term::Literal(
                    Literal::new_language_tagged_literal(lex, tag).unwrap(),
                ))
                .unwrap()
        };
        let simple = |lex: &str| {
            terms
                .id_for(&Term::Literal(Literal::new_simple_literal(lex)))
                .unwrap()
        };
        let iri = |s: &str| {
            terms
                .id_for(&Term::NamedNode(NamedNode::new_unchecked(s)))
                .unwrap()
        };

        // Helper: feed `seq` into a fresh BucketAnchor, close under `eq-sym` +
        // `notEqual`-guarded `eq-trans`, and assert exact parity against `!same_value`.
        let check_exact_closure = |label: &str, seq: &[u64]| -> usize {
            let mut out = Vec::new();
            let mut out_held = Held::new(&budget);
            let mut seen = FxHashSet::default();
            let mut work_held = Held::new(&budget);
            let mut poll = Poll::new(None, None, None);
            {
                let mut emitter = Emitter {
                    g: &g,
                    terms: &terms,
                    same_as,
                    max_out: 10_000,
                    out: &mut out,
                    out_held: &mut out_held,
                    seen: &mut seen,
                    work_held: &mut work_held,
                };
                let mut anchor = None;
                for &v in seq {
                    assert!(
                        feed_single_bucket(&mut anchor, v, false, &mut emitter, &mut poll).unwrap()
                    );
                }
            }
            let mut closed: FxHashSet<(u64, u64)> = FxHashSet::default();
            for t in &out {
                assert!(
                    !same_value(&terms, t[0], t[2]),
                    "{label}: illegal same-value edge emitted ({}, {})",
                    t[0],
                    t[2]
                );
                closed.insert((t[0], t[2]));
                closed.insert((t[2], t[0]));
            }
            loop {
                let cur: Vec<(u64, u64)> = closed.iter().copied().collect();
                let mut added = false;
                for &(x, y) in &cur {
                    for &(y2, z) in &cur {
                        if y == y2 && !same_value(&terms, x, z) && closed.insert((x, z)) {
                            added = true;
                        }
                    }
                }
                if !added {
                    break;
                }
            }
            for &a in seq {
                for &b in seq {
                    assert_eq!(
                        closed.contains(&(a, b)),
                        !same_value(&terms, a, b),
                        "{label}: closure mismatch for ({a}, {b})"
                    );
                }
            }
            out.len()
        };

        // 1. Sol's exact P1-2 counterexample: 4 integers where the first 3 all round to
        //    `33554432.0f32`, plus `"33554432"^^xsd:float` arriving at every position.
        let i32 = typed("33554432", xsd::INTEGER);
        let i33 = typed("33554433", xsd::INTEGER);
        let i34 = typed("33554434", xsd::INTEGER);
        let i36 = typed("33554436", xsd::INTEGER);
        let f32_32 = typed("33554432", xsd::FLOAT);
        let f32_36 = typed("33554436", xsd::FLOAT);
        assert!(same_value(&terms, f32_32, i32));
        assert!(same_value(&terms, f32_32, i33));
        assert!(same_value(&terms, f32_32, i34));
        assert!(!same_value(&terms, f32_32, i36));

        for (label, seq) in [
            ("sol-float-last", [i32, i33, i34, i36, f32_32]),
            ("sol-float-first", [f32_32, i36, i34, i33, i32]),
            ("sol-float-after-1", [i32, f32_32, i33, i34, i36]),
            ("sol-float-after-2", [i32, i33, f32_32, i34, i36]),
            ("sol-float-after-3", [i32, i33, i34, f32_32, i36]),
        ] {
            check_exact_closure(label, &seq);
        }

        // 2. Two-float-bucket non-transitivity where neither float enters `unconnected`:
        //    `(f32_32, f32_36)` has zero common neighbors in the target graph.
        check_exact_closure("two-float-fwd", &[i32, i33, i36, f32_32, f32_36]);
        check_exact_closure("two-float-rev", &[f32_36, f32_32, i36, i33, i32]);

        // 3. 54-bit integers + xsd:double (ULP = 4 at 2^54 = 18014398509481984).
        let d0 = typed("18014398509481984", xsd::INTEGER);
        let d1 = typed("18014398509481985", xsd::INTEGER);
        let d2 = typed("18014398509481986", xsd::INTEGER);
        let d4 = typed("18014398509481988", xsd::INTEGER);
        let dbl0 = typed("18014398509481984", xsd::DOUBLE);
        assert!(same_value(&terms, dbl0, d0));
        assert!(same_value(&terms, dbl0, d1));
        assert!(same_value(&terms, dbl0, d2));
        assert!(!same_value(&terms, dbl0, d4));
        check_exact_closure("double54-last", &[d0, d1, d2, d4, dbl0]);
        check_exact_closure("double54-first", &[dbl0, d4, d2, d1, d0]);

        // 4. xsd:decimal + xsd:float + xsd:double (0.1dec equals both 0.1f and 0.1d while 0.1f != 0.1d).
        let f01 = typed("0.1", xsd::FLOAT);
        let g01 = typed("0.1", xsd::DOUBLE);
        let dec01 = typed("0.1", xsd::DECIMAL);
        let dec02 = typed("0.2", xsd::DECIMAL);
        let f02 = typed("0.2", xsd::FLOAT);
        assert!(same_value(&terms, dec01, f01));
        assert!(same_value(&terms, dec01, g01));
        assert!(!same_value(&terms, f01, g01));
        check_exact_closure("dec-flt-dbl-fwd", &[f01, g01, dec02, dec01, f02]);
        check_exact_closure("dec-flt-dbl-rev", &[f02, dec01, dec02, g01, f01]);

        // 5. Non-numeric colliding literals + mixed exact/float numerics.
        let hi_lo = lang("hello", "en");
        let hi_up = lang("hello", "EN");
        assert!(same_value(&terms, hi_lo, hi_up));
        check_exact_closure("lang-plus-mixed-fwd", &[hi_lo, i32, i33, hi_up, f32_32]);
        check_exact_closure("lang-plus-mixed-rev", &[f32_32, hi_up, i33, i32, hi_lo]);

        // 6. Three pairwise distinct non-numeric anchors stay O(k) even when mixed numerics follow.
        let s_a = simple("a");
        let s_b = simple("b");
        let s_c = simple("c");
        let edges = check_exact_closure(
            "non-numeric-triangle-stays-linear",
            &[s_a, s_b, s_c, i32, i33, i34, i36, f32_32],
        );
        assert_eq!(edges, 7, "non-numeric triangle must emit exactly k-1 edges");

        // 7. Mixed numeric bucket promoted later by a non-literal connects even zero-edge floats.
        let node_a = iri("http://ex.org/a");
        check_exact_closure("mixed-then-iri", &[i32, i33, f32_32, node_a, i36]);
    }

    #[test]
    fn cardinality_matcher_rejects_conflicting_equal_constants() {
        let store = Store::in_memory(StoreOptions::default());
        let terms = Terms::new(store.snapshot());
        let rule_text = "\
@prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
[eq-sym: (?x owl:sameAs ?y), notEqual(?x, ?y) -> (?y owl:sameAs ?x)]
[eq-trans: (?x owl:sameAs ?y), (?y owl:sameAs ?z), notEqual(?x, ?z) -> (?x owl:sameAs ?z)]
[bad-maxc2: (?x owl:maxCardinality ?n), equal(?n, 1), equal(?n, 2), (?x owl:onProperty ?p), (?u rdf:type ?x), (?u ?p ?y1), notLiteral(?y1), (?u ?p ?y2), notLiteral(?y2), notEqual(?y1, ?y2) -> (?y1 owl:sameAs ?y2)]
[bad-maxqc3: (?x owl:maxQualifiedCardinality ?n), equal(?n, 1), equal(?n, 2), (?x owl:onProperty ?p), (?x owl:onClass ?c), (?u rdf:type ?x), (?u ?p ?y1), (?y1 rdf:type ?c), (?u ?p ?y2), (?y2 rdf:type ?c), notEqual(?y1, ?y2) -> (?y1 owl:sameAs ?y2)]
[bad-maxqc4: (?x owl:maxQualifiedCardinality ?n), equal(?n, 1), equal(?n, 2), (?x owl:onProperty ?p), (?x owl:onClass owl:Thing), (?u rdf:type ?x), (?u ?p ?y1), notLiteral(?y1), (?u ?p ?y2), notLiteral(?y2), notEqual(?y1, ?y2) -> (?y1 owl:sameAs ?y2)]
";
        let parsed = crate::parser::parse_rules(rule_text).unwrap();
        let mut warnings = WorkingWarnings::new(&terms.budget());
        let compiled =
            super::super::frontend::compile(&parsed, &terms, &mut warnings, false).unwrap();
        let lowered = compiled.program.lower(&terms.budget()).unwrap();
        let rules = lowered.strata.into_iter().next().unwrap();

        assert!(
            SpanningEqualityPlan::detect(&rules, &terms, false, false)
                .unwrap()
                .is_none(),
            "rules with conflicting equal(?n, 1) and equal(?n, 2) must not be matched"
        );
    }

    #[test]
    fn smallvec_push_charged_pre_admits_heap_spill() {
        // Budget allows 0 heap spill (< 32 * 8 = 256 bytes) while inline capacity (16) fits free.
        let tight = Budget::new(Some(128));
        let mut held = Held::new(&tight);
        let mut v: SmallVec<[u64; 16]> = SmallVec::new();
        for i in 0..16u64 {
            smallvec_push_charged(&mut v, &mut held, i).unwrap();
        }
        assert!(!v.spilled());
        assert_eq!(held.bytes(), 0);
        // 17th push requires heap spill of 32 * 8 = 256 bytes -> must fail BEFORE spilling.
        assert!(smallvec_push_charged(&mut v, &mut held, 16).is_err());
        assert!(
            !v.spilled(),
            "SmallVec must not spill when pre-admission fails"
        );
        assert_eq!(v.len(), 16);

        // With ample budget, spilling succeeds and charges exact heap capacity.
        let ample = Budget::new(Some(64 * 1024));
        let mut held2 = Held::new(&ample);
        let mut v2: SmallVec<[u64; 16]> = SmallVec::new();
        for i in 0..40u64 {
            smallvec_push_charged(&mut v2, &mut held2, i).unwrap();
        }
        assert!(v2.spilled());
        assert_eq!(held2.bytes(), v2.capacity() * size_of::<u64>());
    }

    #[test]
    fn key_list_backtracks_over_firsts_rests_and_cycles() {
        let store = Store::in_memory(StoreOptions::default());
        let terms = Terms::new(store.snapshot());
        let v = Vocab::new(&terms).unwrap();
        let mut g = Graph::default();
        g.add_batch([
            [10, v.owl_has_key, 20],
            [20, v.rdf_first, 101],
            [20, v.rdf_first, 102],
            [20, v.rdf_rest, v.rdf_nil],
            [20, v.rdf_rest, 21],
            [21, v.rdf_first, 101],
            [21, v.rdf_rest, 20],
            [21, v.rdf_rest, v.rdf_nil],
        ]);
        let mut held = Held::new(&Budget::unlimited());
        let mut poll = Poll::new(None, None, None);
        let schemas =
            collect_has_key_schemas(&g, &v, true, true, true, g.len(), &mut held, &mut poll)
                .unwrap();
        let paths: Vec<_> = schemas
            .iter()
            .map(|(_, key, len)| (key.to_vec(), *len))
            .collect();
        assert_eq!(
            paths,
            [
                (vec![101], 1),
                (vec![101], 2),
                (vec![101, 102], 2),
                (vec![102], 1)
            ]
        );
    }

    #[test]
    fn key_list_preserves_shared_tails_and_original_length_after_deduplication() {
        let store = Store::in_memory(StoreOptions::default());
        let terms = Terms::new(store.snapshot());
        let v = Vocab::new(&terms).unwrap();
        let mut g = Graph::default();
        g.add_batch([
            [10, v.owl_has_key, 20],
            [20, v.rdf_first, 101],
            [20, v.rdf_rest, 21],
            [20, v.rdf_rest, 22],
            [21, v.rdf_first, 102],
            [22, v.rdf_first, 103],
            [21, v.rdf_rest, 23],
            [22, v.rdf_rest, 23],
            [23, v.rdf_first, 101],
            [23, v.rdf_rest, 20],
            [23, v.rdf_rest, 24],
            [24, v.rdf_first, 101],
            [24, v.rdf_rest, 25],
            [25, v.rdf_first, 101],
            [25, v.rdf_rest, v.rdf_nil],
        ]);
        let mut held = Held::new(&Budget::unlimited());
        let mut poll = Poll::new(None, None, None);
        let keys =
            collect_has_key_schemas(&g, &v, false, false, true, g.len(), &mut held, &mut poll)
                .unwrap();
        let expected: [KeySchema; 2] = [
            (10, smallvec::smallvec![101, 102], 5),
            (10, smallvec::smallvec![101, 103], 5),
        ];
        assert_eq!(keys, expected);
    }

    #[test]
    fn key_scans_poll_rejected_base_rows_before_any_visible_match() {
        use crate::facts::Base;
        let store = Store::in_memory(StoreOptions::default());
        let mut tx = store.write();
        let mut iri = |name: &str| {
            tx.intern(&NamedNode::new_unchecked(format!("urn:{name}")).into())
                .unwrap()
        };
        let included = iri("included");
        let second = iri("second");
        let excluded = iri("excluded");
        let subject = iri("subject");
        let predicate = iri("key");
        let other = iri("other");
        tx.insert([subject, other, other, included]).unwrap();
        for i in 0..128 {
            let object = tx
                .intern(&NamedNode::new_unchecked(format!("urn:o{i}")).into())
                .unwrap();
            tx.insert([subject, predicate, object, excluded]).unwrap();
        }
        tx.commit().unwrap();
        let snap = store.snapshot();
        let terms = Terms::new(snap.clone());
        let budget = Budget::unlimited();
        // Two inputs force the subject scan through PSO, where the graph
        // check rejects rows inside the scan instead of pruning the range.
        let base = Arc::new(Base::new(snap, &[included, second]).unwrap());
        let g = Graph::with_base_in(base.clone(), &budget).unwrap();
        let (x, p) = (subject.0, predicate.0);
        let mut memo = BaseMemo::new(&g);
        let cancel = AtomicBool::new(true);
        let mut held = Held::new(&budget);
        let mut poll = Poll::new(None, Some(&cancel), None);
        let err = scan_triples(
            &g,
            &mut memo,
            Some(x),
            p,
            None,
            0,
            g.len(),
            &mut held,
            &mut poll,
            |_, _, _| panic!("excluded triple"),
        )
        .unwrap_err();
        assert!(err.to_string().contains("cancelled"));
        assert_eq!(poll.ticks, 32);

        let mut emitter = Emitter {
            g: &g,
            terms: &terms,
            same_as: other.0,
            max_out: 100,
            out: &mut Vec::new(),
            out_held: &mut Held::new(&budget),
            seen: &mut FxHashSet::default(),
            work_held: &mut held,
        };
        let mut poll = Poll::new(None, Some(&cancel), None);
        let err = scan_triples_emit(
            &g,
            &mut memo,
            Some(x),
            p,
            None,
            0,
            g.len(),
            &mut emitter,
            &mut poll,
            |_, _, _| panic!("excluded triple"),
        )
        .unwrap_err();
        assert!(err.to_string().contains("cancelled"));
        assert_eq!(poll.ticks, 32);

        let props = [p, other.0];
        let mut tuples = KeyTuples::new(&g, &props, g.len(), &budget).unwrap();
        let mut poll = Poll::new(None, Some(&cancel), None);
        let err = tuples
            .visit(x, None, &mut poll, |_, _| panic!("excluded tuple"))
            .unwrap_err();
        assert!(err.to_string().contains("cancelled"));
        assert_eq!(poll.ticks, 32);

        // Check the batched API independently of the per-step key scans.
        let mut counted = 0;
        base.for_each_with_metered(
            &mut memo.memo,
            Some(x),
            Some(p),
            None,
            &mut |n| {
                assert!((1..=32).contains(&n));
                counted += n;
                Ok(())
            },
            |_| panic!("excluded triple"),
        )
        .unwrap();
        assert!(counted >= 128);
    }

    #[test]
    fn key_order_polls_inside_a_single_common_prefix() {
        let cancel = AtomicBool::new(true);
        let mut poll = Poll::new(None, Some(&cancel), None);
        let prefix = vec![7; 4096];
        let err = compare_key(&prefix, &prefix, &mut poll).unwrap_err();
        assert!(err.to_string().contains("cancelled"));
        assert!((1..=32).contains(&poll.ticks));
    }

    #[test]
    fn key_tuple_stack_is_charged_and_polls_during_descent() {
        let mut g = Graph::default();
        let props: Vec<_> = (100..2148).collect();
        g.add_batch(props.iter().map(|&p| [10, p, 20]));
        // The key buffer fits, but the first stack spill does not.
        let tight = Budget::new(Some(std::mem::size_of_val(props.as_slice()) + 64));
        let mut scan = KeyTuples::new(&g, &props, g.len(), &tight).unwrap();
        let mut poll = Poll::new(None, None, None);
        let err = scan
            .visit(10, None, &mut poll, |_, _| panic!("unexpected tuple"))
            .unwrap_err();
        assert!(BudgetFailure::from_anyhow(&err).is_some());
        drop(scan);
        assert_eq!(tight.used(), 0);

        let cancel = AtomicBool::new(true);
        let mut poll = Poll::new(None, Some(&cancel), None);
        let budget = Budget::unlimited();
        let mut scan = KeyTuples::new(&g, &props, g.len(), &budget).unwrap();
        let err = scan
            .visit(10, Some(20), &mut poll, |_, _| panic!("unexpected tuple"))
            .unwrap_err();
        assert!(err.to_string().contains("cancelled"));
        assert!((1..=32).contains(&poll.ticks));
        drop(scan);
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn key_tuple_scan_backtracks_and_honours_the_bucket_cap() {
        let mut g = Graph::default();
        g.add_batch([
            [10, 101, 1],
            [10, 101, 2],
            [10, 102, 3],
            [10, 102, 4],
            [10, 103, 5],
        ]);
        let mut scan = KeyTuples::new(&g, &[101, 102, 103], g.len(), &Budget::unlimited()).unwrap();
        let mut poll = Poll::new(None, None, None);
        let mut values = Vec::new();
        let completed = scan
            .visit(10, None, &mut poll, |key, _| {
                values.push(key.to_vec());
                Ok(values.len() < 3)
            })
            .unwrap();
        assert!(!completed);
        assert_eq!(values, [[1, 3, 5], [1, 4, 5], [2, 3, 5]]);
    }

    #[test]
    fn wide_tuple_lookup_polls_on_repeated_prefixes_and_releases_storage() {
        let budget = Budget::unlimited();
        let mut held = Held::new(&budget);
        let mut prefixes = FxHashMap::default();
        let mut poll = Poll::new(None, None, None);
        let mut buf = vec![7; 4096];
        let first = tuple_id(&buf, &mut prefixes, &mut held, &mut poll).unwrap();
        buf[4095] = 8;
        let second = tuple_id(&buf, &mut prefixes, &mut held, &mut poll).unwrap();
        assert_ne!(first, second);
        buf[0] = 8;
        assert_ne!(
            second,
            tuple_id(&buf, &mut prefixes, &mut held, &mut poll).unwrap()
        );
        let cancel = AtomicBool::new(true);
        let mut poll = Poll::new(None, Some(&cancel), None);
        assert!(tuple_id(&buf, &mut prefixes, &mut held, &mut poll).is_err());
        assert_eq!(poll.ticks, 32);
        drop(prefixes);
        drop(held);
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn collect_subject_tuples_pre_admits_spilled_copy() {
        let buf = [200, 201, 202, 203, 204, 205];
        let mut poll = Poll::new(None, None, None);
        let mut prefixes = FxHashMap::default();
        let mut seen = FxHashSet::default();
        let mut out = Vec::new();
        // Leave enough for both tables but one byte too little for the copy.
        let cap = table_grown(0, 0, 1);
        let tables = table_bytes(cap, size_of::<(TupleId, usize)>())
            + table_bytes(cap, size_of::<TupleId>());
        let tight = Budget::new(Some(tables + std::mem::size_of_val(&buf) - 1));
        let mut held = Held::new(&tight);
        let err = record_subject_tuple(
            &buf,
            &mut prefixes,
            &mut seen,
            &mut out,
            &mut held,
            &mut poll,
        )
        .unwrap_err();
        assert!(
            BudgetFailure::from_anyhow(&err).is_some(),
            "expected budget failure, got {err:#}"
        );
        assert_eq!(held.bytes(), tables);
        assert!(out.is_empty());
    }

    #[test]
    fn hash_table_growth_keeps_live_replacement_continuously_held() {
        let cap_for_first_grow = table_grown(0, 0, 1);
        let bytes_first = table_bytes(cap_for_first_grow, size_of::<u64>());
        let cap_for_second_grow = table_grown(cap_for_first_grow, cap_for_first_grow, 1);
        let bytes_second = table_bytes(cap_for_second_grow, size_of::<u64>());

        // Set limit to exact old + new so growth succeeds, and verify held bytes match live
        // table capacity after every step without ever dipping below the replacement charge.
        let budget = Budget::new(Some(bytes_first + bytes_second));
        let mut held = Held::new(&budget);
        let mut set: FxHashSet<u64> = FxHashSet::default();
        for i in 0..=(cap_for_first_grow as u64) {
            assert!(set_insert_charged(&mut set, &mut held, i).unwrap());
            assert_eq!(held.bytes(), table_bytes(set.capacity(), size_of::<u64>()));
        }
        assert!(set.capacity() >= cap_for_second_grow);
        assert_eq!(held.bytes(), table_bytes(set.capacity(), size_of::<u64>()));
        assert!(budget.used() >= held.bytes());

        // Same check for `map_reserve_one_charged`.
        let m_cap1 = table_grown(0, 0, 1);
        let m_bytes1 = table_bytes(m_cap1, size_of::<(u64, u64)>());
        let m_cap2 = table_grown(m_cap1, m_cap1, 1);
        let m_bytes2 = table_bytes(m_cap2, size_of::<(u64, u64)>());
        let m_budget = Budget::new(Some(m_bytes1 + m_bytes2));
        let mut m_held = Held::new(&m_budget);
        let mut map: FxHashMap<u64, u64> = FxHashMap::default();
        for i in 0..=(m_cap1 as u64) {
            map_reserve_one_charged(&mut map, &mut m_held).unwrap();
            map.insert(i, i);
            assert_eq!(
                m_held.bytes(),
                table_bytes(map.capacity(), size_of::<(u64, u64)>())
            );
        }
        assert!(map.capacity() >= m_cap2);
        assert_eq!(
            m_held.bytes(),
            table_bytes(map.capacity(), size_of::<(u64, u64)>())
        );
    }

    #[test]
    fn literal_anchor_drain_polls_cancellation_mid_loop() {
        let store = Store::in_memory(StoreOptions::default());
        let terms = Terms::new(store.snapshot());
        let budget = Budget::unlimited();
        let g = Graph::default();
        let same_as = terms
            .id_for(&Term::NamedNode(NamedNode::new_unchecked(OWL_SAME_AS)))
            .unwrap();

        let mut out = Vec::new();
        let mut out_held = Held::new(&budget);
        let mut seen = FxHashSet::default();
        let mut work_held = Held::new(&budget);
        let abort = AtomicBool::new(false);
        let cancel = AtomicBool::new(false);
        let mut poll = Poll::new(Some(&abort), Some(&cancel), None);
        let mut anchor = None;

        // Populate 2,500 distinct value-equal lexical forms of integer 1.
        let n = 2_500usize;
        {
            let mut emitter = Emitter {
                g: &g,
                terms: &terms,
                same_as,
                max_out: 100_000,
                out: &mut out,
                out_held: &mut out_held,
                seen: &mut seen,
                work_held: &mut work_held,
            };
            for i in 0..n {
                let lex = format!("{}1", "0".repeat(i));
                let id = terms
                    .id_for(&Term::Literal(Literal::new_typed_literal(
                        lex,
                        xsd::INTEGER,
                    )))
                    .unwrap();
                assert!(
                    feed_single_bucket(&mut anchor, id, false, &mut emitter, &mut poll).unwrap()
                );
            }
        }
        assert!(out.is_empty());

        // Flip cancel and start ticks at 1 so only polling INSIDE the drain loop hits 32.
        cancel.store(true, Ordering::Relaxed);
        poll.ticks = 1;
        let lit_two = terms
            .id_for(&Term::Literal(Literal::new_typed_literal(
                "2",
                xsd::INTEGER,
            )))
            .unwrap();
        let res = {
            let mut emitter = Emitter {
                g: &g,
                terms: &terms,
                same_as,
                max_out: 100_000,
                out: &mut out,
                out_held: &mut out_held,
                seen: &mut seen,
                work_held: &mut work_held,
            };
            feed_single_bucket(&mut anchor, lit_two, false, &mut emitter, &mut poll)
        };
        assert!(
            res.is_err(),
            "literal-anchor drain must abort mid-loop on cancellation"
        );
        assert!(
            out.len() < 2_000,
            "drain did not stop early on cancellation: emitted {}",
            out.len()
        );
    }

    #[test]
    fn restriction_membership_loop_polls_cancellation_mid_loop() {
        let store = Store::in_memory(StoreOptions::default());
        let terms = Terms::new(store.snapshot());
        let budget = Budget::unlimited();
        let same_as = terms
            .id_for(&Term::NamedNode(NamedNode::new_unchecked(OWL_SAME_AS)))
            .unwrap();
        let rdf_type = terms
            .id_for(&Term::NamedNode(rdf::TYPE.into_owned()))
            .unwrap();
        let prop = terms
            .id_for(&Term::NamedNode(NamedNode::new_unchecked(
                "http://ex.org/p",
            )))
            .unwrap();
        let subj = terms
            .id_for(&Term::NamedNode(NamedNode::new_unchecked(
                "http://ex.org/u",
            )))
            .unwrap();
        let val = terms
            .id_for(&Term::NamedNode(NamedNode::new_unchecked(
                "http://ex.org/v",
            )))
            .unwrap();

        // Single `(u, prop, v)` triple so outer `scan_triples_emit` ticks only once;
        // 3,000 restrictions so only `subject_in_restrictions` can reach tick 32.
        let mut g = Graph::default();
        g.add_batch(vec![[subj, prop, val]]);
        let restrictions: Vec<u64> = (0..3_000u64).map(|i| 10_000 + i).collect();

        let mut out = Vec::new();
        let mut out_held = Held::new(&budget);
        let mut seen = FxHashSet::default();
        let mut work_held = Held::new(&budget);
        let abort = AtomicBool::new(false);
        let cancel = AtomicBool::new(true);
        let mut poll = Poll::new(Some(&abort), Some(&cancel), None);
        poll.ticks = 1;
        let mut emitter = Emitter {
            g: &g,
            terms: &terms,
            same_as,
            max_out: 100_000,
            out: &mut out,
            out_held: &mut out_held,
            seen: &mut seen,
            work_held: &mut work_held,
        };
        let res = eval_max_card(
            &g,
            &terms,
            rdf_type,
            prop,
            &restrictions,
            None,
            true,
            true,
            0,
            g.len(),
            &mut emitter,
            &mut poll,
        );
        assert!(
            res.is_err(),
            "restriction-membership loop must abort mid-loop on cancellation"
        );
    }

    #[test]
    fn numeric_promotion_sort_and_dedup_polls_cancellation() {
        // First verify `sort_and_dedup_polled` matches `sort_unstable` + `dedup`.
        let mut poll_ok = Poll::new(None, None, None);
        for case in [
            vec![],
            vec![42u64],
            vec![7, 7, 7],
            vec![5, 4, 3, 2, 1],
            vec![9, 1, 5, 1, 9, 3, 3, 2, 8, 5, 0, 7, 4, 6, 2],
        ] {
            let mut got = case.clone();
            let mut expected = case;
            sort_and_dedup_polled(&mut got, &mut poll_ok).unwrap();
            expected.sort_unstable();
            expected.dedup();
            assert_eq!(got, expected);
        }

        let store = Store::in_memory(StoreOptions::default());
        let terms = Terms::new(store.snapshot());
        let budget = Budget::unlimited();
        let g = Graph::default();
        let same_as = terms
            .id_for(&Term::NamedNode(NamedNode::new_unchecked(OWL_SAME_AS)))
            .unwrap();

        let mut out = Vec::new();
        let mut out_held = Held::new(&budget);
        let mut seen = FxHashSet::default();
        let mut work_held = Held::new(&budget);
        let abort = AtomicBool::new(false);
        let cancel = AtomicBool::new(false);
        let mut poll = Poll::new(Some(&abort), Some(&cancel), None);
        let mut anchor = None;

        // Populate a Phase-2 numeric bucket (`third.is_some()`) with 2,500 distinct
        // `xsd:integer` literals plus duplicates so `lit.members` is large and unsorted.
        let n = 2_500usize;
        let mut ids = Vec::with_capacity(n);
        for i in 0..n {
            let id = terms
                .id_for(&Term::Literal(Literal::new_typed_literal(
                    i.to_string(),
                    xsd::INTEGER,
                )))
                .unwrap();
            ids.push(id);
        }
        {
            let mut emitter = Emitter {
                g: &g,
                terms: &terms,
                same_as,
                max_out: 100_000,
                out: &mut out,
                out_held: &mut out_held,
                seen: &mut seen,
                work_held: &mut work_held,
            };
            for &id in ids.iter().rev() {
                assert!(
                    feed_single_bucket(&mut anchor, id, false, &mut emitter, &mut poll).unwrap()
                );
            }
            // Re-feed some members in Phase 2 so `lit.members` contains duplicates too.
            for &id in &ids[..100] {
                assert!(
                    feed_single_bucket(&mut anchor, id, false, &mut emitter, &mut poll).unwrap()
                );
            }
        }
        let edges_before = out.len();
        assert_eq!(edges_before, n - 1);

        // Flip cancel and start ticks at 1 so only polling inside `sort_and_dedup_polled`
        // can hit tick 32 before reaching the all-pairs emission loop.
        cancel.store(true, Ordering::Relaxed);
        poll.ticks = 1;
        let trigger_float = terms
            .id_for(&Term::Literal(Literal::new_typed_literal(
                "999999",
                xsd::FLOAT,
            )))
            .unwrap();
        let res = {
            let mut emitter = Emitter {
                g: &g,
                terms: &terms,
                same_as,
                max_out: 100_000,
                out: &mut out,
                out_held: &mut out_held,
                seen: &mut seen,
                work_held: &mut work_held,
            };
            feed_single_bucket(&mut anchor, trigger_float, false, &mut emitter, &mut poll)
        };
        assert!(
            res.is_err(),
            "numeric promotion sort/dedup must abort promptly on cancellation"
        );
        assert_eq!(
            out.len(),
            edges_before,
            "cancellation must trigger during sort/dedup before emitting all-pairs edges"
        );
        assert!((1..=32).contains(&poll.ticks));

        // Also verify uncancelled promotion deduplicates `lit.members` properly.
        cancel.store(false, Ordering::Relaxed);
        abort.store(false, Ordering::Relaxed);
        let mut anchor2 = None;
        let mut out2 = Vec::new();
        let mut seen2 = FxHashSet::default();
        let mut out_held2 = Held::new(&budget);
        let mut work_held2 = Held::new(&budget);
        let mut poll2 = Poll::new(None, None, None);
        {
            let mut emitter = Emitter {
                g: &g,
                terms: &terms,
                same_as,
                max_out: 100_000,
                out: &mut out2,
                out_held: &mut out_held2,
                seen: &mut seen2,
                work_held: &mut work_held2,
            };
            for &id in &ids[..10] {
                assert!(
                    feed_single_bucket(&mut anchor2, id, false, &mut emitter, &mut poll2).unwrap()
                );
            }
            for &id in &ids[3..10] {
                assert!(
                    feed_single_bucket(&mut anchor2, id, false, &mut emitter, &mut poll2).unwrap()
                );
            }
            assert!(
                feed_single_bucket(&mut anchor2, trigger_float, false, &mut emitter, &mut poll2)
                    .unwrap()
            );
        }
        let lit = anchor2
            .as_ref()
            .and_then(|a| a.lit.as_ref())
            .expect("literal anchor");
        assert!(lit.all_pairs);
        assert_eq!(
            lit.members.len(),
            11,
            "10 deduplicated integers plus promoted float"
        );
    }

    #[test]
    fn sparse_functional_buckets_release_literal_anchor_budget_per_bucket() {
        let store = Store::in_memory(StoreOptions::default());
        let terms = Terms::new(store.snapshot());
        let same_as = terms
            .id_for(&Term::NamedNode(NamedNode::new_unchecked(OWL_SAME_AS)))
            .unwrap();
        let prop = terms
            .id_for(&Term::NamedNode(NamedNode::new_unchecked(
                "http://ex.org/fp",
            )))
            .unwrap();

        // 1. Direct unit check: `BucketAnchor::release` shrinks `work_held` back to 0
        //    for both Phase-1 (`same_first` + `same_alt`) and Phase-2 (`members`) buckets.
        {
            let budget = Budget::unlimited();
            let g = Graph::default();
            let mut out = Vec::new();
            let mut out_held = Held::new(&budget);
            let mut seen = FxHashSet::default();
            let mut work_held = Held::new(&budget);
            let mut poll = Poll::new(None, None, None);

            // Phase 1: two value classes with multiple lexical forms (`same_first` & `same_alt`).
            let mut anchor_p1 = None;
            {
                let mut emitter = Emitter {
                    g: &g,
                    terms: &terms,
                    same_as,
                    max_out: 10_000,
                    out: &mut out,
                    out_held: &mut out_held,
                    seen: &mut seen,
                    work_held: &mut work_held,
                };
                for lex in ["1", "01", "001", "2", "02", "002"] {
                    let id = terms
                        .id_for(&Term::Literal(Literal::new_typed_literal(
                            lex,
                            xsd::INTEGER,
                        )))
                        .unwrap();
                    assert!(
                        feed_single_bucket(&mut anchor_p1, id, false, &mut emitter, &mut poll)
                            .unwrap()
                    );
                }
            }
            let seen_bytes = table_bytes(seen.capacity(), size_of::<[u64; 2]>());
            assert!(
                work_held.bytes() > seen_bytes,
                "Phase-1 bucket must hold LiteralAnchor + same_first + same_alt bytes"
            );
            anchor_p1.unwrap().release(&mut work_held);
            assert_eq!(
                work_held.bytes(),
                seen_bytes,
                "releasing Phase-1 bucket must return all LiteralAnchor/same_first/same_alt bytes"
            );

            // Phase 2: 3+ distinct integers populate `members`.
            let mut anchor_p2 = None;
            {
                let mut emitter = Emitter {
                    g: &g,
                    terms: &terms,
                    same_as,
                    max_out: 10_000,
                    out: &mut out,
                    out_held: &mut out_held,
                    seen: &mut seen,
                    work_held: &mut work_held,
                };
                for i in 0..64u64 {
                    let id = terms
                        .id_for(&Term::Literal(Literal::new_typed_literal(
                            i.to_string(),
                            xsd::INTEGER,
                        )))
                        .unwrap();
                    assert!(
                        feed_single_bucket(&mut anchor_p2, id, false, &mut emitter, &mut poll)
                            .unwrap()
                    );
                }
            }
            let seen_bytes2 = table_bytes(seen.capacity(), size_of::<[u64; 2]>());
            assert!(
                work_held.bytes() > seen_bytes2,
                "Phase-2 bucket must hold LiteralAnchor + members bytes"
            );
            anchor_p2.unwrap().release(&mut work_held);
            assert_eq!(
                work_held.bytes(),
                seen_bytes2,
                "releasing Phase-2 bucket must return all LiteralAnchor/members bytes"
            );
        }

        // 2. End-to-end sparse `eval_functional` check under a tight budget:
        //    40 sparse subjects each with 500 distinct integer literals (499 in [0, ds),
        //    1 in [ds, de)), so `delta_p * 4 = 160 < 20_000 = total_p`.
        //    Each bucket's `lit.members` grows to 512 * 8 = 4,096 bytes (~164 KiB across
        //    40 buckets if leaked). A 96 KiB budget succeeds only when each bucket
        //    releases its `LiteralAnchor` scratch buffers on loop advance.
        let num_buckets = 40usize;
        let vals_per_bucket = 500usize;
        let lits: Vec<u64> = (0..vals_per_bucket)
            .map(|i| {
                terms
                    .id_for(&Term::Literal(Literal::new_typed_literal(
                        i.to_string(),
                        xsd::INTEGER,
                    )))
                    .unwrap()
            })
            .collect();
        let subjects: Vec<u64> = (0..num_buckets)
            .map(|i| {
                terms
                    .id_for(&Term::NamedNode(NamedNode::new_unchecked(format!(
                        "http://ex.org/s{i}"
                    ))))
                    .unwrap()
            })
            .collect();

        let mut g = Graph::default();
        let mut prior = Vec::with_capacity(num_buckets * (vals_per_bucket - 1));
        for &s in &subjects {
            for &v in &lits[..vals_per_bucket - 1] {
                prior.push([s, prop, v]);
            }
        }
        g.add_batch(prior);
        let ds = g.len();
        let delta: Vec<Triple> = subjects
            .iter()
            .map(|&s| [s, prop, lits[vals_per_bucket - 1]])
            .collect();
        g.add_batch(delta);
        let de = g.len();

        assert!(g.count_p(prop, ds, de).saturating_mul(4) < g.count_p(prop, 0, de));

        let tight_limit = 96 * 1024;
        let tight_budget = Budget::new(Some(tight_limit));
        let mut out = Vec::new();
        let mut out_held = Held::new(&tight_budget);
        let mut seen = FxHashSet::default();
        let mut work_held = Held::new(&tight_budget);
        let mut poll = Poll::new(None, None, None);
        {
            let mut emitter = Emitter {
                g: &g,
                terms: &terms,
                same_as,
                max_out: 100_000,
                out: &mut out,
                out_held: &mut out_held,
                seen: &mut seen,
                work_held: &mut work_held,
            };
            eval_functional(
                &g,
                &terms,
                prop,
                false,
                false,
                ds,
                de,
                &mut emitter,
                &mut poll,
            )
            .expect("sparse functional-property buckets must release scratch budget per bucket");
        }
        assert_eq!(out.len(), vals_per_bucket - 1);
        assert!(
            work_held.bytes() < 32 * 1024,
            "work_held retained stale per-bucket charges: {} bytes",
            work_held.bytes()
        );
    }
}

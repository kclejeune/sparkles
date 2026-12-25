//! Locality modules of an open ontology (spec F24, roadmap item 1731): the axioms that
//! preserve every OWL 2 DL entailment over the entities of a seed, and an evaluation of
//! how many entailments a slice of the ontology keeps.
//!
//! ```
//! use sparkles::Dataset;
//! use sparkles::handles::ontology::{OntologyRequest, locality::ModuleRequest};
//! use sparkles::owl::transform::locality::ModuleKind;
//!
//! let ds = Dataset::memory();
//! ds.update(
//!     "PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
//!      PREFIX : <http://ex.org/>
//!      INSERT DATA { :Nucleus rdfs:subClassOf :Organelle . :Leaf rdfs:subClassOf :PlantPart }",
//! )?;
//! let m = ds.ontology().module(
//!     &OntologyRequest::default(),
//!     &ModuleRequest {
//!         seed: vec!["http://ex.org/Nucleus".into()],
//!         kind: ModuleKind::Bottom,
//!         ..Default::default()
//!     },
//!     &Default::default(),
//! )?;
//! assert_eq!(m.logical, 1);
//! # Ok::<_, sparkles::Error>(())
//! ```

use super::classify::conservativity::{
    Named, Names, differences, individual_axioms, named, unmapped_count,
};
use super::classify::{Working, stage_assertion, stage_axioms, working};
use super::{Ontologies, OntologyRequest, Opened, check, text};
use crate::error::{Error, Result};
use crate::sparql::QueryOptions;
use sparkles_owl::classify::consequences::Signature;
use sparkles_owl::classify::{Unmapped, logical};
use sparkles_owl::transform::locality::{self, ModuleError, ModuleKind};
use sparkles_owl::{AnnotationSubject, AnnotationValue, Axiom, AxiomKind, ClassExpression, vocab};
use std::cell::RefCell;
use std::collections::BTreeSet;

/// The entities one seed names at most.
pub const MAX_SEED: usize = 10_000;
/// The axioms a module holds at most unless the request says otherwise.
pub const DEFAULT_MAX_AXIOMS: usize = 10_000;
/// The lost entailments an evaluation lists for each slice.
pub const LISTED: usize = 100;

/// What a module is extracted for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModuleRequest {
    /// the IRIs of the classes, properties, individuals and datatypes that the module
    /// preserves the entailments of
    pub seed: Vec<String>,
    pub kind: ModuleKind,
    /// read the assertions of the store too, without which the module preserves the
    /// entailments of the terminology alone
    pub assertions: bool,
    /// add the annotation assertions, such as labels, about the module's entities
    pub annotations: bool,
    /// refuse a module of more axioms, its annotation assertions included. A module is
    /// never cut.
    pub max_axioms: usize,
}

impl Default for ModuleRequest {
    fn default() -> Self {
        ModuleRequest {
            seed: Vec::new(),
            kind: ModuleKind::Star,
            assertions: true,
            annotations: false,
            max_axioms: DEFAULT_MAX_AXIOMS,
        }
    }
}

/// A module of an open ontology.
pub struct ModuleAnswer {
    pub opened: Opened,
    pub kind: ModuleKind,
    /// the logical axioms, the declarations of the module's entities, then the annotation
    /// assertions the request asked for
    pub axioms: Vec<Axiom>,
    /// how many of [`axioms`](Self::axioms) are logical and not declarations
    pub logical: usize,
    /// the logical axioms of the ontology, declarations left out
    pub total: usize,
    /// the entities over which the module preserves every entailment, sorted
    pub signature: Vec<String>,
    /// the seed's entities that the ontology does not mention
    pub unknown: Vec<String>,
    /// the triples read that map to no axiom, whose meaning no module can keep
    pub unmapped: usize,
    memory: crate::reasoning::memory::Memory,
}

impl ModuleAnswer {
    /// The bytes the answer holds of the request's memory.
    pub(super) fn held(&self) -> u64 {
        self.memory.bytes()
    }
}

/// How a slice answers the entailments of its ontology over a seed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SliceReport {
    /// `bot`, `top` or `star` for a module, `neighborhood` for the axioms that mention a
    /// seed entity, or `given` for the caller's own axioms
    pub name: &'static str,
    /// its logical axioms, declarations left out
    pub axioms: usize,
    /// the entailments of the ontology it keeps
    pub kept: u64,
    /// the entailments of the ontology it loses
    pub lost: u64,
    /// the entailments it has and the ontology does not, which only a slice with axioms
    /// of its own can have
    pub extra: u64,
    /// the first [`LISTED`] entailments lost, in functional-style syntax
    pub missing: Vec<String>,
    /// whether the classification of the slice used every axiom of it
    pub complete: bool,
}

/// An evaluation of slices over one seed.
pub struct SliceEvaluation {
    pub opened: Opened,
    /// the subsumptions between the seed's classes, its unsatisfiable classes and the
    /// types among them of its individuals that the ontology entails
    pub entailments: u64,
    /// whether the classification of the ontology used every axiom
    pub complete: bool,
    pub slices: Vec<SliceReport>,
    memory: crate::reasoning::memory::Memory,
}

impl SliceEvaluation {
    /// The bytes the evaluation holds of the request's memory.
    pub(super) fn held(&self) -> u64 {
        self.memory.bytes()
    }
}

/// Whether an axiom counts as one of the ontology's: neither a declaration nor the typing
/// as `owl:Thing` that stands for one.
fn is_logical(a: &Axiom) -> bool {
    match &a.kind {
        AxiomKind::Declaration(_) => false,
        AxiomKind::ClassAssertion(ClassExpression::Class(c), _) => c.as_str() != vocab::OWL_THING,
        k => logical(k),
    }
}

/// The seed's IRIs, each once.
fn seed_of(seed: &[String]) -> Result<Vec<&str>> {
    let set: BTreeSet<&str> = seed.iter().map(String::as_str).collect();
    if set.is_empty() || set.contains("") {
        return Err(Error::invalid("seed: the IRI of at least one entity"));
    }
    if set.len() > MAX_SEED {
        return Err(Error::invalid(format!(
            "seed: at most {MAX_SEED} entities, not {}",
            set.len()
        )));
    }
    Ok(set.into_iter().collect())
}

/// Extract a module under the controls of `opts`, with its scratch charged to `work`.
/// What stays charged when this returns is the module's own size.
fn extract<'a>(
    given: &[&'a Axiom],
    seed: &[&str],
    kind: ModuleKind,
    max: Option<usize>,
    opts: &QueryOptions,
    work: &Working,
) -> Result<locality::Module<'a>> {
    let base = work.lock().bytes();
    let refused: RefCell<Option<Error>> = RefCell::new(None);
    let keep = |r: Result<()>| match r {
        Ok(()) => true,
        Err(e) => {
            *refused.borrow_mut() = Some(e);
            false
        }
    };
    let out = locality::extract(given, seed, kind, max, &|| !keep(check(opts)), &|bytes| {
        keep(work.lock().cover(base.saturating_add(bytes as u64)))
    });
    if let Some(e) = refused.borrow_mut().take() {
        return Err(e);
    }
    let out = out.map_err(|e| match e {
        ModuleError::Work => Error::invalid(format!("{e}: name fewer entities in 'seed'")),
        ModuleError::TooLarge { .. } => Error::invalid(format!(
            "{e}: raise 'maxAxioms' or name fewer entities in 'seed'"
        )),
        ModuleError::Stopped | ModuleError::Memory => Error::invalid(e.to_string()),
    })?;
    work.lock().shrink_to(base.saturating_add(out.bytes as u64));
    Ok(out)
}

/// The bytes the annotations of an axiom hold, for the memory account.
pub(super) fn annotation_bytes(a: &Axiom) -> usize {
    fn of(a: &sparkles_owl::Annotation) -> usize {
        let value = match &a.value {
            AnnotationValue::Iri(i) => i.as_str().len(),
            AnnotationValue::Literal(l) => {
                l.as_rdf().value().len() + l.as_rdf().datatype().as_str().len()
            }
            AnnotationValue::Anonymous(_) => 32,
        };
        256 + a.property.as_str().len() + value + a.annotations.iter().map(of).sum::<usize>()
    }
    a.annotations.iter().map(of).sum()
}

fn copy(a: &Axiom, work: &Working) -> Result<Axiom> {
    stage_assertion(work, a)?;
    work.lock().grow(annotation_bytes(a) as u64)?;
    Ok(a.clone())
}

impl Ontologies {
    /// Extract the locality module of `m.seed` from the ontology `req` names. For any
    /// axiom whose entities all lie in the answer's signature, the module entails it
    /// exactly when the ontology's axioms do. The extraction runs under the deadline, the
    /// cancellation and the memory budget of `opts`, and an extraction that a bound stops
    /// is an error and never a part of a module.
    pub fn module(
        &self,
        req: &OntologyRequest,
        m: &ModuleRequest,
        opts: &QueryOptions,
    ) -> Result<ModuleAnswer> {
        let seed = seed_of(&m.seed)?;
        let opts = &self.anchored(opts)?;
        let o = self.open_asserted(req, opts)?;
        let work = working(opts, &o);
        let mut unread = Unmapped::default();
        let assertions = if m.assertions {
            individual_axioms(&o, &mut unread, opts, &work)?
        } else {
            Vec::new()
        };
        let unmapped = unmapped_count(&o, &unread, opts, &work)?;
        let given = given(&o, m.assertions, &assertions, &work)?;
        let total = given.iter().filter(|a| is_logical(a)).count();
        let module = extract(&given, &seed, m.kind, Some(m.max_axioms), opts, &work)?;
        // the answer keeps the charge of its copies and of the module's names
        let before = work.lock().bytes();
        work.lock()
            .grow((module.axioms.len() * size_of::<Axiom>()) as u64)?;
        let mut axioms = Vec::with_capacity(module.axioms.len());
        for (i, a) in module.axioms.iter().enumerate() {
            if i & 255 == 0 {
                check(opts)?;
            }
            axioms.push(copy(a, &work)?);
        }
        let logical = axioms.iter().filter(|a| is_logical(a)).count();
        if m.annotations {
            let mut add = |a: &Axiom| -> Result<()> {
                let AxiomKind::AnnotationAssertion(_, AnnotationSubject::Iri(s), _) = &a.kind
                else {
                    return Ok(());
                };
                if module
                    .signature
                    .binary_search_by(|e| e.as_str().cmp(s.as_str()))
                    .is_err()
                {
                    return Ok(());
                }
                if axioms.len() >= m.max_axioms {
                    return Err(Error::invalid(format!(
                        "the module and its annotations hold more than {} axioms: raise 'maxAxioms' or leave out 'annotations'",
                        m.max_axioms
                    )));
                }
                axioms.push(copy(a, &work)?);
                Ok(())
            };
            for (i, a) in o.ontology.axioms.keys().enumerate() {
                if i & 255 == 0 {
                    check(opts)?;
                }
                add(a)?;
            }
            o.assertions_with_memory(opts, Some(&work), |a, _, _| {
                if let Some(a) = a {
                    add(&a)?;
                }
                Ok(true)
            })?;
        }
        let locality::Module {
            kind,
            signature,
            unknown,
            bytes: names,
            ..
        } = module;
        let kept = work.lock().bytes().saturating_sub(before) + names as u64;
        let memory = work.lock().split(kept)?;
        Ok(ModuleAnswer {
            opened: o,
            kind,
            axioms,
            logical,
            total,
            signature,
            unknown,
            unmapped,
            memory,
        })
    }

    /// Classify the ontology `req` names and each slice of it for `seed`, and count the
    /// entailments over the seed that each slice keeps: the subsumptions between its
    /// named classes, its unsatisfiable classes and the types of its individuals. The
    /// slices are the three modules, the axioms that mention an entity of the seed, as a
    /// neighborhood expansion retrieves them, and `given`, the axioms of another
    /// retrieval strategy.
    ///
    /// The evaluation classifies the whole ontology and each slice, so it is meant for
    /// measuring a retrieval strategy offline and not for a request that answers a user.
    pub fn evaluate_slices(
        &self,
        req: &OntologyRequest,
        seed: &[String],
        slice: Option<&[Axiom]>,
        opts: &QueryOptions,
    ) -> Result<SliceEvaluation> {
        let seed = seed_of(seed)?;
        let opts = &self.anchored(opts)?;
        let o = self.open_asserted(req, opts)?;
        let work = working(opts, &o);
        let mut unread = Unmapped::default();
        let assertions = individual_axioms(&o, &mut unread, opts, &work)?;
        let unmapped = unmapped_count(&o, &unread, opts, &work)?;
        let given = given(&o, true, &assertions, &work)?;
        work.lock()
            .grow(seed.iter().map(|s| 64 + 2 * s.len() as u64).sum())?;
        let names: Vec<String> = seed.iter().map(|s| s.to_string()).collect();
        let signature = Signature {
            classes: names.clone(),
            individuals: names,
        };
        let classify = |axioms: &[&Axiom]| -> Result<Named> {
            stage_axioms(&work, axioms.len())?;
            let kinds: Vec<&AxiomKind> = axioms
                .iter()
                .map(|a| &a.kind)
                .filter(|k| logical(k))
                .collect();
            named(
                &kinds,
                true,
                Names::Only(&signature),
                None,
                &Unmapped::default,
                opts,
                &work,
            )
        };
        let full = classify(&given)?;
        // every entailment of the ontology is one that the empty ontology lacks
        let nothing = classify(&[])?;
        let mut entailments = 0u64;
        differences(&signature, &full, &nothing, opts, &work, &mut |_| {
            entailments += 1;
            Ok(())
        })?;
        let mut slices = Vec::new();
        // the bytes the lost entailments of every slice hold, which the evaluation keeps
        let mut listed = 0u64;
        let mut judge = |name: &'static str, axioms: &[&Axiom]| -> Result<u64> {
            let base = work.lock().bytes();
            let slice = classify(axioms)?;
            let mut report = SliceReport {
                name,
                axioms: axioms.iter().filter(|a| is_logical(a)).count(),
                kept: 0,
                lost: 0,
                extra: 0,
                missing: Vec::new(),
                complete: slice.complete,
            };
            let compared = work.lock().bytes();
            differences(&signature, &full, &slice, opts, &work, &mut |d| {
                if d.added {
                    report.extra += 1;
                } else {
                    report.lost += 1;
                    if report.missing.len() < LISTED {
                        // a cut text would not be functional-style syntax
                        work.lock().grow(2 * size_of::<String>() as u64)?;
                        let line = text::display(&d.consequence, usize::MAX, opts, &work)?;
                        report.missing.push(line);
                    }
                }
                Ok(())
            })?;
            report.kept = entailments.saturating_sub(report.lost);
            let kept = work.lock().bytes().saturating_sub(compared);
            slices.push(report);
            drop(slice);
            work.lock().shrink_to(base.saturating_add(kept));
            listed += kept;
            Ok(kept)
        };
        for kind in ModuleKind::ALL {
            let base = work.lock().bytes();
            let module = extract(&given, &seed, kind, None, opts, &work)?;
            let kept = judge(kind.name(), &module.axioms)?;
            drop(module);
            work.lock().shrink_to(base.saturating_add(kept));
        }
        let mut near: Vec<&Axiom> = Vec::new();
        for (i, a) in given.iter().enumerate() {
            if i & 255 == 0 {
                check(opts)?;
            }
            if a.signature()
                .iter()
                .any(|e| seed.binary_search(&e.iri().as_str()).is_ok())
            {
                near.push(a);
            }
        }
        judge("neighborhood", &near)?;
        if let Some(slice) = slice {
            judge("given", &slice.iter().collect::<Vec<_>>())?;
        }
        let complete = full.complete && unmapped == 0;
        let memory = work.lock().split(listed)?;
        Ok(SliceEvaluation {
            opened: o,
            entailments,
            complete,
            slices,
            memory,
        })
    }

    /// Open the asserted ontology `req` names, for an operation whose guarantee is about
    /// asserted axioms.
    fn open_asserted(&self, req: &OntologyRequest, opts: &QueryOptions) -> Result<Opened> {
        req.validate()?;
        if req.inferences {
            return Err(Error::invalid(
                "a module is cut from the asserted axioms: leave out 'inferences'",
            ));
        }
        self.open(req, opts)
    }
}

impl Opened {
    /// The logical axioms of the ontology: those of its terminology, then the assertions
    /// the store holds.
    pub fn logical_axioms(&self, opts: &QueryOptions) -> Result<Vec<Axiom>> {
        let work = working(opts, self);
        let mut out = Vec::new();
        for (i, a) in self.ontology.axioms.keys().enumerate() {
            if i & 255 == 0 {
                check(opts)?;
            }
            if logical(&a.kind) {
                out.push(copy(a, &work)?);
            }
        }
        out.extend(individual_axioms(
            self,
            &mut Unmapped::default(),
            opts,
            &work,
        )?);
        Ok(out)
    }
}

/// The logical axioms and declarations the ontology holds in memory, then `assertions`, the
/// ones streamed from the store. An assertion that is annotated or names a class expression
/// is held in memory, so without `asserted` those are left out as well.
fn given<'a>(
    o: &'a Opened,
    asserted: bool,
    assertions: &'a [Axiom],
    work: &Working,
) -> Result<Vec<&'a Axiom>> {
    stage_axioms(work, o.ontology.axioms.len() + assertions.len())?;
    Ok(o.ontology
        .axioms
        .keys()
        .filter(|a| logical(&a.kind) && (asserted || !a.axiom_type().is_assertion()))
        .chain(assertions)
        .collect())
}

#[cfg(test)]
mod tests;

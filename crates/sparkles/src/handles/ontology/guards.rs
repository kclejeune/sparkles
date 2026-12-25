//! The terminology of an open ontology as closed-world SHACL shapes (spec F21, roadmap
//! item 1330). [`sparkles_owl::guards`] compiles the axioms, and this operation reads
//! them from a dataset, names each shape after its axiom and charges the work to the
//! request. The answer is Turtle, which [`GuardSetting::set_shacl`] installs as a write
//! guard and `Validation::shacl` validates once.
//!
//! [`GuardSetting::set_shacl`]: crate::handles::validation::GuardSetting::set_shacl
//!
//! ```
//! use sparkles::Dataset;
//! use sparkles::handles::ontology::{OntologyRequest, guards::GuardRequest};
//!
//! let ds = Dataset::memory();
//! ds.update(
//!     "PREFIX owl: <http://www.w3.org/2002/07/owl#>
//!      INSERT DATA { <http://ex.org/head> a owl:ObjectProperty, owl:FunctionalProperty }",
//! )?;
//! let g = ds.ontology().shacl_guards(
//!     &OntologyRequest::default(),
//!     &GuardRequest::default(),
//!     &Default::default(),
//! )?;
//! assert!(g.turtle.contains("sh:qualifiedMaxCount 1"));
//! # Ok::<_, sparkles::Error>(())
//! ```

use super::classify::conservativity::unmapped_count;
use super::classify::{stage_axioms, working};
use super::{Ontologies, OntologyRequest, Opened, check, text};
use crate::error::{Error, Result};
use crate::sparql::QueryOptions;
use sha2::{Digest, Sha256};
use sparkles_owl::classify::{Unmapped, logical};
use sparkles_owl::guards::{self, GuardError, GuardOptions, GuardSeverity};
use sparkles_owl::{Axiom, ofn};
use std::cell::RefCell;

/// The shapes one request writes at most unless it says otherwise.
pub const DEFAULT_MAX_SHAPES: usize = 10_000;
/// The axioms left without a shape that an answer lists. All are counted.
pub const LISTED: usize = 1000;
/// The bytes of a listed axiom's text at most.
const MAX_TEXT: usize = 1024;
/// What the IRI of a shape begins with. A digest of its axiom follows, so that the shapes
/// of an axiom keep their names when others change.
pub const SHAPE_PREFIX: &str = "urn:x-sparkles:owl-guard:";

/// What shapes an ontology compiles to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GuardRequest {
    pub severity: GuardSeverity,
    /// refuse an ontology that compiles to more shapes
    pub max_shapes: usize,
}

impl Default for GuardRequest {
    fn default() -> Self {
        GuardRequest {
            severity: GuardSeverity::Violation,
            max_shapes: DEFAULT_MAX_SHAPES,
        }
    }
}

/// An axiom that the shapes do not enforce as a whole.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unenforced {
    /// its functional-style syntax, or the name of its type when that is long
    pub axiom: String,
    pub reason: &'static str,
    /// whether the shapes enforce another part of it
    pub partial: bool,
}

/// The shapes of an open ontology.
pub struct GuardAnswer {
    pub opened: Opened,
    /// the shapes graph
    pub turtle: String,
    /// how many node shapes [`turtle`](Self::turtle) holds
    pub shapes: usize,
    /// how many axioms at least one shape enforces
    pub enforced: usize,
    /// how many axioms no shape enforces as a whole, and the first [`LISTED`] of them
    pub unenforced: usize,
    pub listed: Vec<Unenforced>,
    /// the triples read that map to no axiom, which no shape can enforce
    pub unmapped: usize,
    memory: crate::reasoning::memory::Memory,
}

impl GuardAnswer {
    /// The bytes the answer holds of the request's memory.
    pub(super) fn held(&self) -> u64 {
        self.memory.bytes()
    }
}

impl Ontologies {
    /// Compile the terminology that `req` names into closed-world SHACL shapes. The
    /// compilation runs under the deadline, the cancellation and the memory budget of
    /// `opts`. It reads the asserted axioms, so a request for inferences is refused.
    pub fn shacl_guards(
        &self,
        req: &OntologyRequest,
        g: &GuardRequest,
        opts: &QueryOptions,
    ) -> Result<GuardAnswer> {
        req.validate()?;
        if req.inferences {
            return Err(Error::invalid(
                "guards are compiled from the asserted axioms: leave out 'inferences'",
            ));
        }
        let opts = &self.anchored(opts)?;
        let o = self.open(req, opts)?;
        let work = working(opts, &o);
        let unmapped = unmapped_count(&o, &Unmapped::default(), opts, &work)?;
        stage_axioms(&work, o.ontology.axioms.len())?;
        let given: Vec<&Axiom> = o
            .ontology
            .axioms
            .keys()
            .filter(|a| logical(&a.kind))
            .collect();
        let base = work.lock().bytes();
        let refused: RefCell<Option<Error>> = RefCell::new(None);
        let keep = |r: Result<()>| match r {
            Ok(()) => true,
            Err(e) => {
                *refused.borrow_mut() = Some(e);
                false
            }
        };
        let renderer = ofn::Renderer::default();
        let name = |a: &Axiom, i: usize| -> std::result::Result<String, GuardError> {
            let held = work.lock().bytes();
            let text = match text::axiom(&renderer, a, opts, &work) {
                Ok(text) => text,
                Err(e) => {
                    keep(Err(e));
                    return Err(GuardError::Stopped);
                }
            };
            let digest = Sha256::digest(text.as_bytes());
            drop(text);
            work.lock().shrink_to(held);
            let hex: String = digest.iter().take(16).map(|b| format!("{b:02x}")).collect();
            Ok(format!("{SHAPE_PREFIX}{hex}-{i}"))
        };
        let options = GuardOptions {
            severity: g.severity,
            max_shapes: g.max_shapes,
            ..Default::default()
        };
        let out = guards::compile(&given, &options, &name, &|| !keep(check(opts)), &|bytes| {
            keep(work.lock().cover(base.saturating_add(bytes as u64)))
        });
        if let Some(e) = refused.borrow_mut().take() {
            return Err(e);
        }
        let out = out.map_err(|e| match e {
            GuardError::Shapes(_) => {
                Error::invalid(format!("{e}: raise 'maxShapes' or name a smaller ontology"))
            }
            e => Error::invalid(e.to_string()),
        })?;
        work.lock().shrink_to(base.saturating_add(out.bytes as u64));
        let mut listed = Vec::new();
        for l in out.left.iter().take(LISTED) {
            check(opts)?;
            let a = given[l.axiom];
            let axiom = renderer
                .axiom_bounded(a, MAX_TEXT)
                .unwrap_or_else(|| a.kind.axiom_type().name().to_string());
            work.lock()
                .grow((axiom.len() + 2 * size_of::<Unenforced>()) as u64)?;
            listed.push(Unenforced {
                axiom,
                reason: l.reason,
                partial: l.partial,
            });
        }
        let kept = work.lock().bytes().saturating_sub(base);
        let memory = work.lock().split(kept)?;
        Ok(GuardAnswer {
            opened: o,
            turtle: out.turtle,
            shapes: out.shapes,
            enforced: out.enforced,
            unenforced: out.left.len(),
            listed,
            unmapped,
            memory,
        })
    }
}

#[cfg(test)]
mod tests;

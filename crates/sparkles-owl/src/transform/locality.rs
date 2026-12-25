//! Locality modules as a public operation (spec F24, roadmap item 1731): the part of an
//! ontology that preserves every OWL 2 DL entailment over a seed signature.
//!
//! [`extract`] answers the `⊥`, `⊤` or `⊤⊥*` module of the seed's entities under the
//! syntactic locality rules of Cuenca Grau, Horrocks, Kazakov and Sattler (JAIR 2008),
//! which the classifier's coverage also uses. For a module `M` of an ontology `O` and
//! any axiom `α` whose entities lie in the module's signature, `O ⊨ α` exactly when
//! `M ⊨ α`. A star module is contained in the modules of the other two kinds, so it is
//! the default. An axiom whose locality the rules cannot decide, such as a DL-safe rule or
//! a datatype definition, stays in every module, which only makes it larger.
//!
//! A module that the bounds of the caller cut short would lose entailments silently, so
//! the extraction answers an error and never a partial module.
//!
//! ```
//! use sparkles_owl::{model::*, transform::locality::{self, ModuleKind}};
//! let c = |s: &str| Class::new(format!("http://ex.org/{s}"));
//! let axioms = [
//!     Axiom::sub_class_of(c("Nucleus"), c("Organelle")),
//!     Axiom::sub_class_of(c("Organelle"), c("CellPart")),
//!     Axiom::sub_class_of(c("Leaf"), c("PlantPart")),
//! ];
//! let given: Vec<&Axiom> = axioms.iter().collect();
//! let m = locality::extract(&given, &["http://ex.org/Nucleus"], ModuleKind::Bottom,
//!     None, &|| false, &|_| true).unwrap();
//! assert_eq!(m.axioms, [&axioms[0], &axioms[1]]);
//! ```

use super::module::{ExtractedModule, LocalityIndex, Meter, Stopped};
use crate::model::{Axiom, AxiomKind};

/// Which locality a module is extracted by.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ModuleKind {
    /// `⊥`-locality, ROBOT's `BOT`: what the seed's entities are subsumed by
    Bottom,
    /// `⊤`-locality, ROBOT's `TOP`: what the seed's entities subsume
    Top,
    /// both in alternation until neither removes an axiom, ROBOT's `STAR`: the smallest
    #[default]
    Star,
}

impl ModuleKind {
    /// Every kind, in the order the interfaces list them.
    pub const ALL: [ModuleKind; 3] = [ModuleKind::Bottom, ModuleKind::Top, ModuleKind::Star];

    /// `bot`, `top` or `star`.
    pub fn name(self) -> &'static str {
        match self {
            ModuleKind::Bottom => "bot",
            ModuleKind::Top => "top",
            ModuleKind::Star => "star",
        }
    }

    /// The kind [`name`](Self::name) names, in either case, as ROBOT writes it in capitals.
    pub fn parse(s: &str) -> Option<ModuleKind> {
        ModuleKind::ALL
            .into_iter()
            .find(|k| k.name().eq_ignore_ascii_case(s))
    }
}

/// Why an extraction answered no module.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModuleError {
    /// the caller's `stop` said so
    Stopped,
    /// the caller's `admit` refused a growth of the extraction's state
    Memory,
    /// the extraction passed its bound on the axioms it looks at
    Work,
    /// the module holds more axioms than the caller takes
    TooLarge { axioms: usize, limit: usize },
}

impl std::fmt::Display for ModuleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ModuleError::Stopped => f.write_str("the module extraction was stopped"),
            ModuleError::Memory => f.write_str("the module extraction passed its memory budget"),
            ModuleError::Work => f.write_str("the module extraction passed its work bound"),
            ModuleError::TooLarge { axioms, limit } => write!(
                f,
                "the module holds {axioms} axioms, more than the {limit} asked for"
            ),
        }
    }
}

impl std::error::Error for ModuleError {}

impl From<Stopped> for ModuleError {
    fn from(s: Stopped) -> Self {
        match s {
            Stopped::Caller => ModuleError::Stopped,
            Stopped::Memory => ModuleError::Memory,
        }
    }
}

/// A module of the axioms given to [`extract`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Module<'a> {
    pub kind: ModuleKind,
    /// its logical axioms and the declarations of its signature, in the order given
    pub axioms: Vec<&'a Axiom>,
    /// the IRIs of the seed and of the module's logical axioms, sorted: the module
    /// preserves every entailment whose entities are all among them
    pub signature: Vec<String>,
    /// the IRIs of the seed that no logical axiom or declaration given names, sorted
    pub unknown: Vec<String>,
    /// the estimated bytes the module holds
    pub bytes: usize,
}

/// The `kind` module of the entities `seed` among `axioms`. The seed holds IRIs of
/// classes, properties, named individuals and datatypes, and an IRI that several kinds of
/// entity share stands for all of them. `max_axioms` refuses a larger module.
///
/// `stop` is asked while the axioms are indexed and the module grows, and a true answer
/// ends the extraction. `admit` is asked with the estimated bytes the extraction would
/// hold at once before each growth past its peak, and a false answer ends it.
pub fn extract<'a>(
    axioms: &[&'a Axiom],
    seed: &[&str],
    kind: ModuleKind,
    max_axioms: Option<usize>,
    stop: &dyn Fn() -> bool,
    admit: &dyn Fn(usize) -> bool,
) -> Result<Module<'a>, ModuleError> {
    if stop() {
        return Err(ModuleError::Stopped);
    }
    let meter = Meter::new(Some(admit));
    let mut kinds: Vec<&'a AxiomKind> = Vec::new();
    if !meter.reserve(&mut kinds, axioms.len()) {
        return Err(ModuleError::Memory);
    }
    kinds.extend(axioms.iter().map(|a| &a.kind));
    let mut index = LocalityIndex::build(&kinds, stop, &meter)?;
    let module = match kind {
        ModuleKind::Bottom => index.bottom_module_iris(seed, None, stop, &meter),
        ModuleKind::Top => index.top_module_iris(seed, None, stop, &meter),
        ModuleKind::Star => index.star_module_iris(seed, None, stop, &meter),
    }?
    .ok_or(ModuleError::Work)?;
    if let Some(limit) = max_axioms
        && module.axioms.len() > limit
    {
        return Err(ModuleError::TooLarge {
            axioms: module.axioms.len(),
            limit,
        });
    }
    let before = meter.mark();
    let signature = signature_of(&index, &module, seed, stop, &meter)?;
    let unknown = unknown_of(axioms, &index, seed, stop, &meter)?;
    // The module's rows are references into `axioms`, in its order.
    let mut out: Vec<&'a Axiom> = Vec::new();
    if !meter.reserve(&mut out, module.axioms.len()) {
        return Err(ModuleError::Memory);
    }
    let mut rows = module.axioms.iter().peekable();
    for (i, &a) in axioms.iter().enumerate() {
        if i % 1024 == 0 && stop() {
            return Err(ModuleError::Stopped);
        }
        if rows.next_if(|k| std::ptr::eq(**k, &a.kind)).is_some() {
            out.push(a);
        }
    }
    debug_assert!(rows.peek().is_none(), "the rows keep the order given");
    let bytes = meter.mark().saturating_sub(before);
    Ok(Module {
        kind,
        axioms: out,
        signature,
        unknown,
        bytes,
    })
}

fn push_name(meter: &Meter<'_>, out: &mut Vec<String>, name: &str) -> Result<(), ModuleError> {
    if !meter.grow(name.len()) || !meter.push(out, name.to_string()) {
        return Err(ModuleError::Memory);
    }
    Ok(())
}

fn signature_of(
    index: &LocalityIndex<'_>,
    module: &ExtractedModule<'_>,
    seed: &[&str],
    stop: &dyn Fn() -> bool,
    meter: &Meter<'_>,
) -> Result<Vec<String>, ModuleError> {
    let mut out = Vec::new();
    let names = module
        .preserved_ids
        .iter()
        .filter_map(|&id| index.name(id))
        .chain(seed.iter().copied().filter(|iri| index.id(iri).is_none()));
    for (i, name) in names.enumerate() {
        if i % 1024 == 0 && stop() {
            return Err(ModuleError::Stopped);
        }
        push_name(meter, &mut out, name)?;
    }
    out.sort_unstable();
    out.dedup();
    Ok(out)
}

fn unknown_of(
    axioms: &[&Axiom],
    index: &LocalityIndex<'_>,
    seed: &[&str],
    stop: &dyn Fn() -> bool,
    meter: &Meter<'_>,
) -> Result<Vec<String>, ModuleError> {
    let mut out = Vec::new();
    for iri in seed.iter().filter(|iri| index.id(iri).is_none()) {
        push_name(meter, &mut out, iri)?;
    }
    out.sort_unstable();
    out.dedup();
    if out.is_empty() {
        return Ok(out);
    }
    let mut declared = Vec::new();
    if !meter.reserve(&mut declared, out.len()) {
        return Err(ModuleError::Memory);
    }
    declared.resize(out.len(), false);
    for (i, a) in axioms.iter().enumerate() {
        if i % 1024 == 0 && stop() {
            return Err(ModuleError::Stopped);
        }
        if let AxiomKind::Declaration(e) = &a.kind
            && let Ok(at) = out.binary_search_by(|iri| iri.as_str().cmp(e.iri().as_str()))
        {
            declared[at] = true;
        }
    }
    let mut keep = declared.iter().map(|d| !d);
    out.retain(|_| keep.next().unwrap_or(true));
    meter.free(size_of::<bool>() * declared.capacity());
    Ok(out)
}

#[cfg(test)]
mod tests;

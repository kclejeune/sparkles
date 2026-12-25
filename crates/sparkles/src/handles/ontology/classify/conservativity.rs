//! Whether an edit is conservative over the names an ontology already had (roadmap item
//! 1730), and whether a slice of an ontology keeps its entailments over a set of names
//! (roadmap item 1731). Both classify two ontologies and compare the named consequences
//! that [`sparkles_owl::classify::consequences`] defines: the subsumptions between named
//! classes, the unsatisfiable classes and the named types of individuals.

use super::super::text;
use super::*;
use sparkles_owl::Class;
use sparkles_owl::Individual;
use sparkles_owl::classify::Taxonomy;
use sparkles_owl::classify::consequences::{
    Controls, Difference, NamedTypes, Side, Signature, compare,
};

/// What a conservativity check compares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConservativityRequest {
    /// classify the assertions with the terminology and compare the types of individuals
    pub assertions: bool,
    /// refuse to judge when either classification left something out
    pub require_complete: bool,
    /// the most differences listed. Every difference is counted.
    pub list: usize,
    /// the most bytes of a listed difference, past which it is cut and ends with `…`
    pub text: usize,
}

impl Default for ConservativityRequest {
    fn default() -> Self {
        ConservativityRequest {
            assertions: true,
            require_complete: false,
            list: 20,
            text: 4096,
        }
    }
}

/// What an edit changes about the names the ontology had before it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Conservativity {
    /// the consequences that hold after the edit and did not before
    pub added: u64,
    /// the consequences that held before the edit and do not after
    pub lost: u64,
    /// the first differences in functional-style syntax after `added` or `lost`
    pub listed: Vec<String>,
    /// whether the classification before the edit used every axiom
    pub complete_before: bool,
    /// whether the classification after the edit used every axiom
    pub complete_after: bool,
    /// the class and individual names compared
    pub names: usize,
}

/// One classified ontology, reduced to what a comparison reads.
pub(in super::super) struct Named {
    pub(in super::super) consistent: bool,
    pub(in super::super) complete: bool,
    /// the estimated bytes that stay charged for this side and the names it added
    pub(in super::super) bytes: u64,
    taxonomy: Taxonomy,
    types: NamedTypes,
}

impl Named {
    fn side(&self) -> Side<'_> {
        Side {
            consistent: self.consistent,
            taxonomy: &self.taxonomy,
            types: &self.types,
        }
    }
}

/// Which names a side is read for.
pub(in super::super) enum Names<'s> {
    /// every class and individual of the ontology, which the side then adds to the list
    All(&'s mut Signature),
    Only(&'s Signature),
}

/// Classify `axioms` and keep the hierarchy and the types of the individuals. The
/// saturation is dropped, and its memory given back to `work`, before this returns.
pub(in super::super) fn named(
    axioms: &[&AxiomKind],
    assertions: bool,
    names: Names<'_>,
    dropped: Option<&mut Dropped<'_>>,
    unmapped: &dyn Fn() -> Unmapped,
    opts: &QueryOptions,
    work: &Working,
) -> Result<Named> {
    let base = work.lock().bytes();
    let mut saturation = Saturation::new();
    let request = ClassifyRequest {
        assertions,
        ..Default::default()
    };
    let (out, _) = run(
        &mut saturation,
        ClassifyRun {
            axioms,
            changes: None,
            par: admit(0, opts)?,
            opts,
            request: &request,
            dropped,
            unmapped,
            work,
            reused_credit: 0,
        },
    )?;
    let mut kept = 0u64;
    let mut poll = || check(opts);
    let mut charge = |bytes: u64| {
        kept = kept.saturating_add(bytes);
        work.lock().grow(bytes)
    };
    let mut controls = Controls::new(&mut poll, &mut charge);
    let mut types = NamedTypes::default();
    // an inconsistent ontology says the same about every name
    let read_types = assertions && out.consistent;
    if read_types {
        work.lock().grow(saturation.description_memory() as u64)?;
    }
    let capture = |signature: &Signature, only, controls: &mut Controls<'_, Error>| {
        NamedTypes::capture(&saturation, signature, only, controls)?.ok_or_else(|| {
            Error::invalid("the classification kept no answer about the individuals")
        })
    };
    match names {
        Names::All(signature) => {
            *signature = Signature::of_classes(&out.taxonomy, &mut controls)?;
            if read_types {
                types = capture(signature, None, &mut controls)?;
                // a second copy of each name, admitted like the first
                let bytes: usize = types.individuals().map(|i| i.len() + 32).sum();
                work.lock().grow(bytes as u64)?;
                signature.individuals = types.individuals().map(str::to_string).collect();
            }
        }
        Names::Only(signature) if read_types => {
            types = capture(
                signature,
                Some(signature.individuals.as_slice()),
                &mut controls,
            )?;
        }
        Names::Only(_) => {}
    }
    drop(saturation);
    // what is left is the taxonomy, the types and at most two copies of the names
    let bytes = (out.taxonomy.estimated_bytes() as u64).saturating_add(kept.saturating_mul(2));
    let named = Named {
        bytes,
        consistent: out.consistent,
        complete: out.complete,
        taxonomy: out.taxonomy.clone(),
        types,
    };
    drop(out);
    work.lock().shrink_to(base.saturating_add(bytes));
    Ok(named)
}

/// Call `each` with every difference between two sides over the names of `signature`. What
/// `each` charges to `work` stays charged when this returns, and the comparison's own
/// memory does not.
pub(in super::super) fn differences(
    signature: &Signature,
    before: &Named,
    after: &Named,
    opts: &QueryOptions,
    work: &Working,
    each: &mut dyn FnMut(Difference<'_>) -> Result<()>,
) -> Result<()> {
    let base = work.lock().bytes();
    let mut poll = || check(opts);
    let mut charge = |bytes: u64| work.lock().grow(bytes);
    let mut controls = Controls::new(&mut poll, &mut charge);
    let mut kept = 0u64;
    compare(
        signature,
        before.side(),
        after.side(),
        &mut controls,
        &mut |d| {
            let held = work.lock().bytes();
            each(d)?;
            kept += work.lock().bytes().saturating_sub(held);
            Ok(())
        },
    )?;
    work.lock().shrink_to(base.saturating_add(kept));
    Ok(())
}

/// The assertions of an open ontology that a classification with assertions reads, and a
/// typing as `owl:Thing` of every individual that only a declaration names, so that such
/// an individual is met. A triple that maps to no axiom is added to `unread`.
pub(in super::super) fn individual_axioms(
    o: &Opened,
    unread: &mut Unmapped,
    opts: &QueryOptions,
    work: &Working,
) -> Result<Vec<Axiom>> {
    let mut out: Vec<Axiom> = Vec::new();
    o.assertions_with_memory(opts, Some(work), |ax, t, _| {
        match classified(ax, t) {
            Some(ax) if logical(&ax.kind) => {
                stage_assertion(work, &ax)?;
                stage_axioms(work, 1)?;
                out.push(ax);
            }
            Some(_) => {}
            None => {
                work.lock().grow(triple_copy_bytes(t))?;
                unread.push(t);
            }
        }
        Ok(true)
    })?;
    let mut names: Vec<&str> = Vec::new();
    let mut charged = 0u64;
    for (i, (iri, kinds)) in o.ontology.typed_iris().enumerate() {
        if i & 1023 == 0 {
            check(opts)?;
        }
        if !kinds.has(EntityKind::NamedIndividual) {
            continue;
        }
        if names.len() == names.capacity() {
            // the old buffer stays until it is copied
            let more = names.len().max(64);
            let bytes = ((names.len() + more) * size_of::<&str>()) as u64;
            work.lock().grow(bytes)?;
            charged += bytes;
            names.reserve_exact(more);
        }
        names.push(iri);
    }
    names.sort_unstable();
    names.dedup();
    let typed = |iri: &str| Axiom::class_assertion(Class::thing(), Individual::named(iri));
    // what the assertion of an empty name takes, to which each name adds its length
    let bare = 2 * sparkles_owl::classify::axiom_copy_bytes(&typed("").kind) as u64;
    for (i, &iri) in names.iter().enumerate() {
        if i & 1023 == 0 {
            check(opts)?;
        }
        // an IRI has no length limit, so its copy is admitted before it is made
        work.lock().grow(bare + 2 * iri.len() as u64)?;
        stage_axioms(work, 1)?;
        out.push(typed(iri));
    }
    drop(names);
    let held = work.lock().bytes();
    work.lock().shrink_to(held.saturating_sub(charged));
    Ok(out)
}

/// Classify an open ontology for a comparison over `names`.
fn named_ontology(
    o: &Opened,
    assertions: bool,
    names: Names<'_>,
    opts: &QueryOptions,
    work: &Working,
) -> Result<Named> {
    stage_axioms(work, o.ontology.axioms.len())?;
    let mut axioms = logical_axioms(&o.ontology);
    let rules = o.ontology.rule_triples(opts)?;
    let mut unread = Unmapped::default();
    let individuals = if assertions {
        individual_axioms(o, &mut unread, opts, work)?
    } else {
        Vec::new()
    };
    stage_axioms(work, individuals.len())?;
    axioms.extend(individuals.iter().map(|a| &a.kind));
    stage_unmapped(o, rules, &unread, work)?;
    let seen = RefCell::new(None);
    let refused = RefCell::new(None);
    // the terminology alone still counts a triple that maps to no axiom as left out
    let mut unread_assertions = |_: &mut dyn FnMut(&AxiomKind) -> bool| {
        visit_assertions(o, opts, &seen, work, &refused, |_| Ok(true))
    };
    let unmapped = || {
        let listed = rules.sample.iter().map(|i| &o.ontology.triples[*i]);
        classified_unmapped(&o.ontology, rules.count, listed, &unread, &seen)
    };
    let dropped: Option<&mut Dropped<'_>> = if assertions {
        None
    } else {
        Some(&mut unread_assertions)
    };
    let answer = named(&axioms, assertions, names, dropped, &unmapped, opts, work);
    if let Some(error) = refused.borrow_mut().take() {
        return Err(error);
    }
    check(opts)?;
    answer
}

/// Opens one state, charging what it reads to the account it is given.
type Open<'o> = dyn Fn(&Working) -> Result<Opened> + 'o;

/// Classify the ontology of each state in turn and compare them over the names of the
/// first. One state's ontology and saturation are freed before the other is opened.
pub(in super::super) fn check_conservativity(
    before: &Open<'_>,
    after: &Open<'_>,
    c: &ConservativityRequest,
    opts: &QueryOptions,
    work: &Working,
) -> Result<Conservativity> {
    let state = |which: &str, e: Error| match e {
        Error::Invalid(m) => Error::invalid(format!("the state {which} the change: {m}")),
        e => e,
    };
    let judge = |which: &str, open: &Open<'_>, names: Names<'_>| -> Result<Named> {
        let base = work.lock().bytes();
        let o = open(work).map_err(|e| state(which, e))?;
        let named =
            named_ontology(&o, c.assertions, names, opts, work).map_err(|e| state(which, e))?;
        drop(o);
        work.lock().shrink_to(base.saturating_add(named.bytes));
        if c.require_complete && !named.complete {
            return Err(Error::invalid(format!(
                "the classification of the state {which} the change is incomplete"
            )));
        }
        Ok(named)
    };
    let mut signature = Signature::default();
    let old = judge("before", before, Names::All(&mut signature))?;
    let new = judge("after", after, Names::Only(&signature))?;
    let mut out = Conservativity {
        complete_before: old.complete,
        complete_after: new.complete,
        names: signature.classes.len() + signature.individuals.len(),
        ..Default::default()
    };
    differences(&signature, &old, &new, opts, work, &mut |d| {
        let (count, sign) = if d.added {
            (&mut out.added, "added")
        } else {
            (&mut out.lost, "lost")
        };
        *count += 1;
        if out.listed.len() < c.list {
            work.lock().grow(2 * size_of::<String>() as u64)?;
            out.listed.push(text::display(
                &format_args!("{sign} {}", d.consequence),
                c.text,
                opts,
                work,
            )?);
        }
        Ok(())
    })?;
    Ok(out)
}

/// How many triples of `o` map to no axiom, with those of `unread`, which a slice of the
/// axioms cannot account for.
pub(in super::super) fn unmapped_count(
    o: &Opened,
    unread: &Unmapped,
    opts: &QueryOptions,
    work: &Working,
) -> Result<usize> {
    let rules = o.ontology.rule_triples(opts)?;
    let base = work.lock().bytes();
    stage_unmapped(o, rules, unread, work)?;
    let listed = rules.sample.iter().map(|i| &o.ontology.triples[*i]);
    let count = classified_unmapped(
        &o.ontology,
        rules.count,
        listed,
        unread,
        &RefCell::new(None),
    )
    .count;
    work.lock().shrink_to(base);
    Ok(count)
}

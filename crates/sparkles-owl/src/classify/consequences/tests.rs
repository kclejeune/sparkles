use super::*;
use crate::classify::Classification;
use crate::model::{Axiom, AxiomKind};

fn read(body: &str) -> Vec<Axiom> {
    crate::ofn_read::parse(&format!(
        "Prefix(:=<http://e/#>)\nOntology(<http://e/o>\n{body}\n)"
    ))
    .unwrap()
    .axioms
    .into_iter()
    .collect()
}

fn run(body: &str) -> (Saturation, Classification) {
    let axioms = read(body);
    let kinds: Vec<&AxiomKind> = axioms.iter().map(|a| &a.kind).collect();
    let mut s = Saturation::new();
    let c = s.classify(&kinds, None, &Default::default()).unwrap();
    (s, c)
}

/// The differences between two ontologies over the names of the first, without their
/// prefix, under controls that a test can tighten.
fn changes_within(
    before: &str,
    after: &str,
    poll: &mut dyn FnMut() -> Result<(), &'static str>,
    charge: &mut dyn FnMut(u64) -> Result<(), &'static str>,
) -> Result<Vec<String>, &'static str> {
    let (s0, c0) = run(before);
    let (s1, c1) = run(after);
    let mut c = Controls::new(poll, charge);
    let mut signature = Signature::of_classes(&c0.taxonomy, &mut c)?;
    let t0 = NamedTypes::capture(&s0, &signature, None, &mut c)?.unwrap();
    signature.individuals = t0.individuals().map(str::to_string).collect();
    let t1 = NamedTypes::capture(&s1, &signature, Some(&signature.individuals), &mut c)?.unwrap();
    let mut out = Vec::new();
    compare(
        &signature,
        Side {
            consistent: c0.consistent,
            taxonomy: &c0.taxonomy,
            types: &t0,
        },
        Side {
            consistent: c1.consistent,
            taxonomy: &c1.taxonomy,
            types: &t1,
        },
        &mut c,
        &mut |d| {
            let sign = if d.added { '+' } else { '-' };
            out.push(format!("{sign} {}", d.consequence).replace("http://e/#", ":"));
            Ok(())
        },
    )?;
    Ok(out)
}

fn changes(before: &str, after: &str) -> Vec<String> {
    changes_within(before, after, &mut || Ok(()), &mut |_| Ok(())).unwrap()
}

const BASE: &str = "
SubClassOf(:A :B)
SubClassOf(:C :D)
ClassAssertion(:A :i)
";

#[test]
fn an_edit_of_new_names_alone_is_conservative() {
    assert!(changes(BASE, BASE).is_empty());
    let more =
        format!("{BASE}\nSubClassOf(:New :A)\nSubClassOf(:B :Above)\nClassAssertion(:New :j)");
    assert_eq!(changes(BASE, &more), Vec::<String>::new());
}

#[test]
fn a_new_name_that_joins_old_ones_is_reported() {
    // no axiom of the edit relates two old names, and no old name is added or removed
    let joined = format!("{BASE}\nSubClassOf(:B :New)\nSubClassOf(:New :C)");
    assert_eq!(
        changes(BASE, &joined),
        [
            "+ SubClassOf(<:A> <:C>)",
            "+ SubClassOf(<:A> <:D>)",
            "+ SubClassOf(<:B> <:C>)",
            "+ SubClassOf(<:B> <:D>)",
            "+ ClassAssertion(<:C> <:i>)",
            "+ ClassAssertion(<:D> <:i>)",
        ]
    );
}

#[test]
fn a_lost_consequence_is_reported() {
    assert_eq!(
        changes(BASE, "SubClassOf(:C :D)\nClassAssertion(:A :i)"),
        ["- SubClassOf(<:A> <:B>)", "- ClassAssertion(<:B> <:i>)"]
    );
    // a class and an individual that left altogether
    assert_eq!(
        changes(BASE, "SubClassOf(:C :D)"),
        [
            "- SubClassOf(<:A> <:B>)",
            "- ClassAssertion(<:A> <:i>)",
            "- ClassAssertion(<:B> <:i>)",
        ]
    );
}

#[test]
fn an_unsatisfiable_class_is_reported_once() {
    let bad = format!("{BASE}\nSubClassOf(:C owl:Nothing)");
    assert_eq!(
        changes(BASE, &bad),
        ["+ SubClassOf(<:C> <http://www.w3.org/2002/07/owl#Nothing>)"]
    );
    assert_eq!(
        changes(&bad, BASE),
        ["- SubClassOf(<:C> <http://www.w3.org/2002/07/owl#Nothing>)"]
    );
    assert!(changes(&bad, &bad).is_empty());
}

#[test]
fn inconsistency_is_the_only_difference_reported() {
    let bad = format!("{BASE}\nSubClassOf(:B owl:Nothing)");
    assert_eq!(changes(BASE, &bad), ["+ the ontology is inconsistent"]);
    assert_eq!(changes(&bad, BASE), ["- the ontology is inconsistent"]);
    assert!(changes(&bad, &bad).is_empty());
}

#[test]
fn a_class_equivalent_to_thing_is_above_every_name() {
    let top = format!("{BASE}\nSubClassOf(owl:Thing :D)");
    assert_eq!(
        changes(BASE, &top),
        [
            "+ SubClassOf(<:A> <:D>)",
            "+ SubClassOf(<:B> <:D>)",
            "+ ClassAssertion(<:D> <:i>)",
        ]
    );
    // the names that a side lacks are still below it
    assert_eq!(
        changes(BASE, "SubClassOf(owl:Thing :D)"),
        [
            "- SubClassOf(<:A> <:B>)",
            "+ SubClassOf(<:A> <:D>)",
            "+ SubClassOf(<:B> <:D>)",
            "- ClassAssertion(<:A> <:i>)",
            "- ClassAssertion(<:B> <:i>)",
            "+ ClassAssertion(<:D> <:i>)",
        ]
    );
}

#[test]
fn a_refused_growth_and_a_stop_end_the_comparison() {
    let mut before = String::new();
    for i in 0..60 {
        before.push_str(&format!("SubClassOf(:C{i} :C{})\n", i + 1));
        before.push_str(&format!("ClassAssertion(:C{i} :i{i})\n"));
    }
    let after = format!("{before}\nSubClassOf(:C60 :C0)");
    let mut peak = 0u64;
    let mut polls = 0usize;
    let found = changes_within(
        &before,
        &after,
        &mut || {
            polls += 1;
            Ok(())
        },
        &mut |b| {
            peak += b;
            Ok(())
        },
    )
    .unwrap();
    assert!(found.iter().all(|f| f.starts_with('+')));
    // each class gains the ones below it, and each individual the types below its own
    assert_eq!(found.len(), 60 * 61 / 2 + 59 * 60 / 2);
    assert!(polls > 60, "{polls}");
    for part in 0..8 {
        let cap = peak * part / 8;
        let mut held = 0;
        let refused = changes_within(&before, &after, &mut || Ok(()), &mut |b| {
            held += b;
            if held > cap { Err("memory") } else { Ok(()) }
        });
        assert_eq!(refused.unwrap_err(), "memory", "{part}");
        let mut left = polls * part as usize / 8;
        let stopped = changes_within(
            &before,
            &after,
            &mut || {
                if left == 0 {
                    return Err("stopped");
                }
                left -= 1;
                Ok(())
            },
            &mut |_| Ok(()),
        );
        assert_eq!(stopped.unwrap_err(), "stopped", "{part}");
    }
}

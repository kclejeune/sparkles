//! The depth bound Λ of the Nom rule (roadmap item 1283). A run that would need an
//! auxiliary constant deeper than Λ leaves the inference out, so it passes its counting
//! bound and answers as a run that passed it does, never with a subsumption that the
//! ontology does not entail. This binary sets Λ to one before its only run reads it.

use sparkles_owl::classify::{Classifier, Consistency, Expansion, Limits};
use sparkles_owl::model::*;
use sparkles_owl::ofn_read;

const EX: &str = "http://ex.org/";

#[test]
fn a_constant_past_the_depth_bound_passes_the_counting_bound() {
    // SAFETY: this binary has one test, which sets the variable before any thread reads it
    unsafe { std::env::set_var("SPARKLES_ROOTED_NOM_DEPTH", "1") };
    let ax = ofn_read::parse(&format!(
        "Prefix(:=<{EX}>)\nPrefix(owl:=<http://www.w3.org/2002/07/owl#>)\nOntology(
         InverseFunctionalObjectProperty(:r)
         SubClassOf(:A1 ObjectSomeValuesFrom(:r ObjectSomeValuesFrom(:r ObjectOneOf(:o))))
         SubClassOf(:A2 ObjectSomeValuesFrom(:r ObjectSomeValuesFrom(:r ObjectOneOf(:o))))
         ClassAssertion(:A1 :a)
         SubClassOf(:A1 :P)
         SubClassOf(:Z ObjectUnionOf(:Z1 :Z2)))"
    ))
    .unwrap()
    .axioms;
    for (threads, expansion) in [(1, Expansion::Cautious), (4, Expansion::Eager)] {
        let mut k = Classifier::of(&ax);
        let out = k
            .classify(&Limits {
                threads,
                expansion,
                counting: true,
                rooted: true,
                ..Limits::default()
            })
            .unwrap();
        assert!(out.stats.dl_counting_over, "the depth bound left no trace");
        assert_ne!(out.consistency, Consistency::Inconsistent);
        let p = Class::new(format!("{EX}P"));
        let a2 = Class::new(format!("{EX}A2"));
        assert!(!out.taxonomy.is_subclass(&p, &a2));
    }
}

//! High `SPARKLES_ROOTED_NOM_DEPTH` override with a single bound-one role and a tight
//! memory cap (roadmap item 1283). With one constant and width 1, an unclamped depth loop
//! would grow `NomIx::bases` linearly up to the 2^30 id cap before checking `Limits::max_memory`.
//! Clamping the depth bound and admitting `NomIx` construction keeps the index tiny so the
//! ontology classifies cleanly within a small memory budget.

use sparkles_owl::classify::{Classifier, Consistency, Limits};
use sparkles_owl::ofn_read;

const EX: &str = "http://ex.org/";

#[test]
fn high_nom_depth_override_stays_within_small_memory_cap_for_bound_one_role() {
    // SAFETY: this binary has one test, which sets the variable before any thread reads it.
    unsafe { std::env::set_var("SPARKLES_ROOTED_NOM_DEPTH", "1000000") };
    let ax = ofn_read::parse(&format!(
        "Prefix(:=<{EX}>)\nPrefix(owl:=<http://www.w3.org/2002/07/owl#>)\nOntology(
         InverseFunctionalObjectProperty(:r)
         SubClassOf(:A ObjectSomeValuesFrom(:r ObjectOneOf(:o)))
         SubClassOf(:Z ObjectUnionOf(:Z1 :Z2)))"
    ))
    .unwrap()
    .axioms;
    let mut k = Classifier::of(&ax);
    let out = k
        .classify(&Limits {
            threads: 1,
            counting: true,
            rooted: true,
            max_memory: Some(2 * 1024 * 1024),
            ..Limits::default()
        })
        .expect("clamped NomIx must fit well inside 2 MiB");
    assert_eq!(out.consistency, Consistency::Consistent);
    assert!(out.complete);
}

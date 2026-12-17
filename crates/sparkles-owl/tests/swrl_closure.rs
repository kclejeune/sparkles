//! Compare SWRL answers with the OWL assertions entailed by the same rules.

use sparkles_owl::classify::{Consistency, Limits, Saturation};
use sparkles_owl::ofn_read;
use std::collections::BTreeSet;

fn classify(body: &str) -> (Consistency, bool, BTreeSet<String>) {
    let doc = ofn_read::parse(&format!(
        "Prefix(:=<http://ex.org/>) Prefix(xsd:=<http://www.w3.org/2001/XMLSchema#>)
         Prefix(swrlb:=<http://www.w3.org/2003/11/swrlb#>) Ontology({body})"
    ))
    .unwrap();
    let rows: Vec<_> = doc.axioms.iter().map(|a| &a.kind).collect();
    let mut sat = Saturation::new();
    let result = sat.classify(&rows, None, &Limits::default()).unwrap();
    let mut hits = BTreeSet::new();
    let _ = sat.visit_realization(&mut |ind, types| {
        for ty in types {
            if ty == "http://ex.org/Hit" {
                hits.insert(ind.to_owned());
                break;
            }
        }
        true
    });
    (result.consistency, result.complete, hits)
}

#[test]
fn swrl_late_equality_matches_ground_consequences_and_clashes() {
    let base = r#"
        FunctionalObjectProperty(:f)
        ObjectPropertyAssertion(:f :root :a)
        ObjectPropertyAssertion(:f :root :alias)
        ObjectPropertyAssertion(:p :left :a)
        ObjectPropertyAssertion(:q :right :alias)
        DataPropertyAssertion(:d :alias "01"^^xsd:integer)
        SubObjectPropertyOf(ObjectPropertyChain(:p ObjectInverseOf(:q)) :path)
    "#;
    let rule = r#"DLSafeRule(
        Body(ObjectPropertyAtom(:path :left Variable(:x))
             DataPropertyAtom(:d :a "1.0"^^xsd:decimal))
        Head(ClassAtom(:Hit Variable(:x))))"#;
    for clash in ["", "ClassAssertion(ObjectComplementOf(:Hit) :right)"] {
        let reference = classify(&format!("{base} ClassAssertion(:Hit :right) {clash}"));
        assert!(reference.1);
        if clash.is_empty() {
            assert_eq!(reference.0, Consistency::Consistent);
            assert_eq!(
                reference.2,
                BTreeSet::from(["http://ex.org/right".to_owned()])
            );
        } else {
            assert_eq!(reference.0, Consistency::Inconsistent);
        }
        assert_eq!(classify(&format!("{base} {rule} {clash}")), reference);
    }
}

#[test]
fn swrl_numeric_promotion_does_not_coalesce_literal_facts() {
    let base = r#"
        SameIndividual(:a :alias)
        FunctionalDataProperty(:d)
        DataPropertyAssertion(:d :alias "1"^^xsd:integer)
    "#;
    let matching = r#"DLSafeRule(
        Body(DataPropertyAtom(:d :a Variable(:v))
             BuiltInAtom(swrlb:lessThan Variable(:v) "2.0"^^xsd:double))
        Head())"#;
    let distinct = r#"DLSafeRule(
        Body(DataPropertyAtom(:d :a "1.0"^^xsd:double)) Head())"#;
    let unknown = r#"DLSafeRule(
        Body(DataPropertyAtom(:d :a Variable(:v))
             BuiltInAtom(swrlb:equal Variable(:v) "1.0"^^xsd:double))
        Head())"#;
    for (rule, consistency, complete) in [
        (matching, Consistency::Inconsistent, true),
        (distinct, Consistency::Consistent, true),
        (unknown, Consistency::Unknown, false),
    ] {
        let actual = classify(&format!("{base} {rule}"));
        assert_eq!((actual.0, actual.1), (consistency, complete), "{rule}");
    }
}

#[test]
fn swrl_ground_builtin_obeys_admission_and_cancellation() {
    use sparkles_owl::{
        Literal,
        classify::{Error, SwrlResult, swrl_evaluate},
    };
    let iri = "http://www.w3.org/2003/11/swrlb#add";
    let one = Literal::typed("1", "http://www.w3.org/2001/XMLSchema#integer");
    let args = [None, Some(one.clone()), Some(one)];
    let cancelled = Limits {
        cancelled: Some(std::sync::Arc::new(|| true)),
        ..Limits::default()
    };
    assert!(matches!(
        swrl_evaluate(iri, &args, &cancelled, &|_| true),
        Err(Error::Cancelled)
    ));
    assert!(matches!(
        swrl_evaluate(iri, &args, &Limits::default(), &|_| false),
        Err(Error::Memory { .. })
    ));
    assert!(
        matches!(swrl_evaluate(iri, &args, &Limits::default(), &|_| true), Ok(Some(SwrlResult::BindFirst(l))) if l.0.value() == "2")
    );
}

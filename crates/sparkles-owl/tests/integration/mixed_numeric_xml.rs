//! Supplemental source identity for the numeric/XML baseline. An XML literal's value is
//! its exclusive canonical form (item 663), which is the only spelling in its lexical
//! space (item 1743), which the RDF/XML reader writes for `rdf:parseType="Literal"`.
use sparkles_owl::classify::{Classifier, Excluded, Gap, Limits};
use sparkles_owl::profiles::{self, CheckOptions, Profile};
use sparkles_owl::read::{Mode, Ontology};
use sparkles_owl::{model::*, ofn_read, vocab};
use std::time::{Duration, Instant};

const VALID_XML: &str = "<p:a xmlns:p=\"urn:mixed:element\"></p:a>";
const INVALID_XML: &str = "<p:a/>";

fn class(name: &str) -> Class {
    Class::new(format!("urn:mixed-numeric-xml:{name}"))
}

fn ontology(text: &str) -> Ontology {
    let doc = ofn_read::parse(text).expect("frozen mixed OFN fixture");
    Ontology::from_axioms(doc.header, doc.axioms, Mode::Strict)
}

fn xml_axiom(xml: &str) -> Axiom {
    Axiom::sub_class_of(
        class("Xml"),
        ClassExpression::DataHasValue(
            DataProperty::new("urn:mixed-numeric-xml:xml"),
            Literal::typed(xml, vocab::RDF_XML_LITERAL),
        ),
    )
}

#[test]
fn mixed_valid_xml_is_compared_while_huge_numeric_equality_entails_named_class() {
    let ontology = ontology(include_str!("../fixtures/mixed_numeric_xml/valid.ofn"));
    let expected_xml = xml_axiom(VALID_XML);
    assert!(ontology.axioms.contains_key(&expected_xml));
    let reports = profiles::check(
        &ontology,
        &[Profile::Dl, Profile::El],
        CheckOptions::default(),
    );
    assert_eq!(
        reports
            .iter()
            .map(|report| report.profile)
            .collect::<Vec<_>>(),
        vec![Profile::El, Profile::Dl]
    );
    for report in reports {
        assert!(
            report.conforms,
            "{:?}: {:?}",
            report.profile, report.violations
        );
        assert!(!report.truncated);
        assert!(report.violations.is_empty());
    }

    let mut classifier = Classifier::of(ontology.axiom_set());
    let result = classifier
        .classify(&Limits {
            el_only: true,
            threads: 1,
            deadline: Some(Instant::now() + Duration::from_secs(10)),
            max_memory: Some(64 * 1024 * 1024),
            ..Limits::default()
        })
        .expect("small mixed EL classification must finish within its real limits");
    assert!(result.complete_for_taken);
    assert!(result.consistent);
    assert!(result.taxonomy.is_subclass(&class("A"), &class("B")));
    assert!(
        !result
            .taxonomy
            .is_subclass(&class("A"), &class("Different"))
    );
    assert!(!result.taxonomy.unsatisfiable().any(|c| c == &class("A")));
    // the canonical literal equals itself and differs from a different element's, and
    // no axiom is used in part
    assert!(
        result
            .taxonomy
            .is_subclass(&class("Xml"), &class("SameXml"))
    );
    assert!(
        !result
            .taxonomy
            .is_subclass(&class("Xml"), &class("OtherXml"))
    );
    assert_eq!(classifier.excluded(), Vec::<Excluded>::new());
}

/// A functional data property with two values that are one XML value, as in
/// WebOnt-miscellaneous-202, is consistent, and with two values that differ in leading
/// text, as in WebOnt-miscellaneous-203, is not, in the EL-only and default runs. The
/// spellings are those the RDF/XML reader writes, taken to their canonical form as the
/// loaders take them (item 1743).
#[test]
fn functional_xml_values_compare_by_canonical_form() {
    let doc = |a: &str, b: &str| {
        let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
        format!(
            "Prefix(:=<urn:x:>)\nPrefix(rdf:=<http://www.w3.org/1999/02/22-rdf-syntax-ns#>)\n\
             Ontology(\nDeclaration(DataProperty(:fp))\nDeclaration(NamedIndividual(:i))\n\
             FunctionalDataProperty(:fp)\n\
             DataPropertyAssertion(:fp :i \"{}\"^^rdf:XMLLiteral)\n\
             DataPropertyAssertion(:fp :i \"{}\"^^rdf:XMLLiteral)\n)",
            esc(a),
            esc(b)
        )
    };
    let xhtml = "http://www.w3.org/1999/xhtml";
    let first = format!(
        "<br xmlns=\"{xhtml}\"></br>\n<img src=\"vn.png\" alt=\"Venn diagram\" xmlns=\"{xhtml}\"></img>"
    );
    let second = format!(
        "<br xmlns=\"{xhtml}\"\n/>\n<img xmlns='{xhtml}' alt\n= 'Venn diagram' src=\"vn.png\" />"
    );
    let leading = format!("\n{first}");
    let ingest = |s: &str| {
        sparkles_owl::datatypes::xml_literal_value(s)
            .expect("an XML value")
            .into_owned()
    };
    assert_eq!(ingest(&first), ingest(&second));
    let (first, second, leading) = (ingest(&first), ingest(&second), ingest(&leading));
    for el_only in [true, false] {
        let limits = Limits {
            el_only,
            threads: 1,
            ..Limits::default()
        };
        let same = ontology(&doc(&first, &second));
        let result = Classifier::of(same.axiom_set()).classify(&limits).unwrap();
        assert!(result.consistent, "el_only={el_only}: one XML value");
        let different = ontology(&doc(&first, &leading));
        let mut c = Classifier::of(different.axiom_set());
        let result = c.classify(&limits).unwrap();
        assert!(!result.consistent, "el_only={el_only}: two XML values");
        assert!(
            !c.excluded()
                .iter()
                .any(|e| matches!(e.gap, Gap::Partial(_))),
            "{:?}",
            c.excluded()
        );
    }
}

#[test]
fn mixed_unbound_xml_prefix_reports_the_specific_lexical_diagnostic() {
    let ontology = ontology(include_str!("../fixtures/mixed_numeric_xml/invalid.ofn"));
    let expected_xml = xml_axiom(INVALID_XML);
    assert!(ontology.axioms.contains_key(&expected_xml));
    let reports = profiles::check(
        &ontology,
        &[Profile::Dl, Profile::El],
        CheckOptions::default(),
    );
    assert_eq!(
        reports
            .iter()
            .map(|report| report.profile)
            .collect::<Vec<_>>(),
        vec![Profile::El, Profile::Dl]
    );
    for report in reports {
        assert!(!report.conforms, "{:?}", report.profile);
        assert!(!report.truncated);
        let [violation] = report.violations.as_slice() else {
            panic!("unexpected diagnostics: {:?}", report.violations);
        };
        assert_eq!(violation.axiom.as_ref(), Some(&expected_xml));
        assert_eq!(violation.graph, Some(0));
        assert_eq!(violation.rule, "OWL 2 Structural Specification §5.7");
        assert_eq!(
            violation.message,
            "the lexical form of \"<p:a/>\"^^rdf:XMLLiteral is not in the lexical space of <http://www.w3.org/1999/02/22-rdf-syntax-ns#XMLLiteral>"
        );
    }
}

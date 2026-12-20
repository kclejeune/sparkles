//! Kept property hierarchies and individual types (roadmap item 1380).
use super::super::classify::ClassifyRequest;
use super::*;
use crate::Dataset;

const BASE: &str = "PREFIX : <http://ex.org/> PREFIX owl: <http://www.w3.org/2002/07/owl#> PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#> PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>";
const EX: &str = "http://ex.org/";

const ONTOLOGY: &str = "
    :A a owl:Class . :B a owl:Class . :C a owl:Class .
    :A rdfs:subClassOf :B . :B rdfs:subClassOf :C .
    :hasPart a owl:ObjectProperty . :hasComponent a owl:ObjectProperty .
    :hasPiece a owl:ObjectProperty . :relatedTo a owl:ObjectProperty .
    :hasPart rdfs:subPropertyOf :relatedTo .
    :hasPart owl:equivalentProperty :hasComponent .
    :hasPiece rdfs:subPropertyOf :hasPart .
    :age a owl:DatatypeProperty . :years a owl:DatatypeProperty .
    :years rdfs:subPropertyOf :age .
    :x a owl:NamedIndividual , :A .
    :y a owl:NamedIndividual , :C .
    :z a owl:NamedIndividual .
";

fn ds() -> Dataset {
    let ds = Dataset::memory();
    ds.update(&format!("{BASE} INSERT DATA {{ {ONTOLOGY} }}"))
        .unwrap();
    ds
}

fn classify(ds: &Dataset, assertions: bool) {
    let c = ClassifyRequest {
        assertions,
        threads: 1,
        ..ClassifyRequest::default()
    };
    ds.ontology()
        .classify(&OntologyRequest::default(), &c, &QueryOptions::default())
        .unwrap();
}

fn page(ds: &Dataset, part: Part, about: Option<&str>, assertions: bool) -> Vec<String> {
    let q = KeptQuery {
        part,
        about: about.map(|a| format!("{EX}{a}")),
        assertions,
        ..KeptQuery::default()
    };
    let read = ds
        .ontology()
        .kept_classification(&OntologyRequest::default(), &q, &QueryOptions::default())
        .unwrap();
    assert_eq!(read.status, Status::Available, "{read:?}");
    read.page
        .unwrap()
        .items
        .iter()
        .map(|i| {
            i["iri"]
                .as_str()
                .unwrap()
                .trim_start_matches(EX)
                .to_string()
        })
        .collect()
}

#[test]
fn object_and_data_property_hierarchies_are_kept() {
    let ds = ds();
    classify(&ds, false);
    let mut roots = page(&ds, Part::ObjectRoots, None, false);
    roots.sort();
    assert_eq!(roots, ["relatedTo"]);
    // hasPart and hasComponent are one group under relatedTo, over hasPiece
    let parents = page(&ds, Part::ObjectParents, Some("hasPiece"), false);
    assert_eq!(parents, ["hasComponent"]);
    assert_eq!(
        page(&ds, Part::ObjectEquivalents, Some("hasPart"), false),
        ["hasComponent"]
    );
    assert_eq!(
        page(&ds, Part::ObjectChildren, Some("relatedTo"), false),
        ["hasComponent"]
    );
    assert_eq!(
        page(&ds, Part::ObjectChildren, Some("hasPart"), false),
        ["hasPiece"]
    );
    assert_eq!(page(&ds, Part::DataRoots, None, false), ["age"]);
    assert_eq!(page(&ds, Part::DataParents, Some("years"), false), ["age"]);
    // a terminology-only result has no individual types
    let read = ds
        .ontology()
        .kept_classification(
            &OntologyRequest::default(),
            &KeptQuery::default(),
            &QueryOptions::default(),
        )
        .unwrap();
    let meta = read.result.unwrap();
    assert_eq!(meta.entailments.object_properties, "available");
    assert_eq!(meta.entailments.individuals, "notRequested");
    assert_eq!(meta.entailments.object_property_count, 4);
    assert_eq!(meta.entailments.data_property_count, 2);
    assert!(meta.capabilities.contains(&"objectPropertyHierarchy"));
    assert!(!meta.capabilities.contains(&"namedIndividualTypes"));
}

#[test]
fn individual_types_are_direct_and_members_read_back() {
    let ds = ds();
    classify(&ds, true);
    assert_eq!(page(&ds, Part::Types, Some("x"), true), ["A"]);
    assert_eq!(page(&ds, Part::Types, Some("y"), true), ["C"]);
    assert!(page(&ds, Part::Types, Some("z"), true).is_empty());
    assert_eq!(page(&ds, Part::Members, Some("A"), true), ["x"]);
    assert_eq!(page(&ds, Part::Members, Some("C"), true), ["y"]);
    // B has x only as an indirect member, which the direct-type index leaves out
    assert!(page(&ds, Part::Members, Some("B"), true).is_empty());
    let read = ds
        .ontology()
        .kept_classification(
            &OntologyRequest::default(),
            &KeptQuery {
                assertions: true,
                ..KeptQuery::default()
            },
            &QueryOptions::default(),
        )
        .unwrap();
    let meta = read.result.unwrap();
    assert_eq!(meta.entailments.individuals, "available");
    // declared-only z is realized alongside asserted x and y
    assert_eq!(meta.entailments.individual_count, 3);
    assert!(meta.capabilities.contains(&"namedIndividualTypes"));
}

#[test]
fn entailment_parts_validate_their_selectors() {
    let r = OntologyRequest::default();
    let q = |part, about: Option<&str>, assertions| KeptQuery {
        part,
        about: about.map(str::to_string),
        assertions,
        ..KeptQuery::default()
    };
    assert!(q(Part::ObjectParents, None, false).validate(&r).is_err());
    assert!(
        q(Part::ObjectRoots, Some("http://ex.org/p"), false)
            .validate(&r)
            .is_err()
    );
    assert!(
        q(Part::Types, Some("http://ex.org/x"), false)
            .validate(&r)
            .is_err()
    );
    assert!(
        q(Part::Types, Some("http://ex.org/x"), true)
            .validate(&r)
            .is_ok()
    );
    assert!(q(Part::DataRoots, None, false).validate(&r).is_ok());
}

#[test]
fn entailments_change_with_the_result_pin() {
    let ds = ds();
    classify(&ds, false);
    let first = ds
        .ontology()
        .kept_classification(
            &OntologyRequest::default(),
            &KeptQuery::default(),
            &QueryOptions::default(),
        )
        .unwrap()
        .result
        .unwrap()
        .result_id;
    ds.update(&format!(
        "{BASE} INSERT DATA {{ :relatedTo rdfs:subPropertyOf :linkedTo . :linkedTo a owl:ObjectProperty . }}"
    ))
    .unwrap();
    // a continuation pinned to the first result refuses the new commit
    let stale = ds
        .ontology()
        .kept_classification(
            &OntologyRequest::default(),
            &KeptQuery {
                part: Part::ObjectRoots,
                result_id: Some(first),
                ..KeptQuery::default()
            },
            &QueryOptions::default(),
        )
        .unwrap();
    assert_ne!(stale.status, Status::Available);
    classify(&ds, false);
    assert_eq!(page(&ds, Part::ObjectRoots, None, false), ["linkedTo"]);
}

fn read(ds: &Dataset, part: Part, about: &str, assertions: bool) -> KeptRead {
    let q = KeptQuery {
        part,
        about: Some(format!("{EX}{about}")),
        assertions,
        ..KeptQuery::default()
    };
    ds.ontology()
        .kept_classification(&OntologyRequest::default(), &q, &QueryOptions::default())
        .unwrap()
}

#[test]
fn declared_properties_without_axioms_are_roots() {
    let ds = ds();
    ds.update(&format!(
        "{BASE} INSERT DATA {{ :lone a owl:ObjectProperty . :alone a owl:DatatypeProperty . }}"
    ))
    .unwrap();
    classify(&ds, false);
    let mut roots = page(&ds, Part::ObjectRoots, None, false);
    roots.sort();
    assert_eq!(roots, ["lone", "relatedTo"]);
    let mut roots = page(&ds, Part::DataRoots, None, false);
    roots.sort();
    assert_eq!(roots, ["age", "alone"]);
    let meta = ds
        .ontology()
        .kept_classification(
            &OntologyRequest::default(),
            &KeptQuery::default(),
            &QueryOptions::default(),
        )
        .unwrap()
        .result
        .unwrap();
    assert_eq!(meta.entailments.object_property_count, 5);
    assert_eq!(meta.entailments.data_property_count, 3);
}

#[test]
fn a_class_equivalent_to_owl_thing_is_a_direct_type() {
    // without a named class equivalent to owl:Thing, an individual typed by owl:Thing
    // alone (whether declared-only or asserted as owl:Thing) has no named direct type
    let plain = ds();
    plain
        .update(&format!(
            "{BASE} INSERT DATA {{ :u a owl:NamedIndividual , owl:Thing . }}"
        ))
        .unwrap();
    classify(&plain, true);
    assert!(page(&plain, Part::Types, Some("z"), true).is_empty());
    assert!(page(&plain, Part::Types, Some("u"), true).is_empty());

    let ds = ds();
    ds.update(&format!(
        "{BASE} INSERT DATA {{ :Everything a owl:Class ; owl:equivalentClass owl:Thing . :w a owl:NamedIndividual , :Everything . }}"
    ))
    .unwrap();
    classify(&ds, true);
    assert_eq!(page(&ds, Part::Types, Some("w"), true), ["Everything"]);
    // declared-only z is also directly typed by a named class equivalent to owl:Thing
    assert_eq!(page(&ds, Part::Types, Some("z"), true), ["Everything"]);
    // a more specific type still hides it
    assert_eq!(page(&ds, Part::Types, Some("x"), true), ["A"]);
    assert_eq!(page(&ds, Part::Types, Some("y"), true), ["C"]);
    let mut members = page(&ds, Part::Members, Some("Everything"), true);
    members.sort();
    assert_eq!(members, ["w", "z"]);
    // an undeclared individual still has no kept types
    assert!(page(&ds, Part::Types, Some("missing"), true).is_empty());
}

#[test]
fn property_and_individual_parts_answer_no_class_status() {
    let ds = ds();
    classify(&ds, true);
    assert!(
        read(&ds, Part::ObjectParents, "hasPiece", true)
            .entity
            .is_none()
    );
    assert!(
        read(&ds, Part::DataEquivalents, "age", true)
            .entity
            .is_none()
    );
    assert!(read(&ds, Part::Types, "x", true).entity.is_none());
    // members and the class parts name a class
    assert!(read(&ds, Part::Members, "A", true).entity.is_some());
    assert!(read(&ds, Part::Parents, "A", true).entity.is_some());
}

#[test]
fn a_capture_past_the_request_memory_is_left_out_and_keeps_its_charge() {
    use super::super::classify::{ENTAILMENT_CHARGE, ENTAILMENT_ROOM};
    // with room, every part is kept, and the charge left on the request's memory when the
    // capture returns is exactly what it kept, for the result's retention to take over
    let ds = ds();
    ENTAILMENT_CHARGE.with(|c| c.set(None));
    classify(&ds, true);
    let (charge, kept) = ENTAILMENT_CHARGE.with(|c| c.take()).unwrap();
    assert!(kept > 0);
    assert_eq!(charge, kept);
    assert_eq!(page(&ds, Part::Types, Some("x"), true), ["A"]);
    // when the request's memory refuses a buffer, the parts are left out as unavailable,
    // nothing stays charged and the reads refuse them while the class taxonomy reads
    let ds = self::ds();
    ENTAILMENT_ROOM.with(|r| r.set(Some(64)));
    classify(&ds, true);
    let (charge, kept) = ENTAILMENT_CHARGE.with(|c| c.take()).unwrap();
    assert_eq!((charge, kept), (0, 0));
    let q = KeptQuery {
        assertions: true,
        ..KeptQuery::default()
    };
    let read = ds
        .ontology()
        .kept_classification(&OntologyRequest::default(), &q, &QueryOptions::default())
        .unwrap();
    let meta = read.result.unwrap();
    assert_eq!(meta.entailments.object_properties, "unavailable");
    assert_eq!(meta.entailments.data_properties, "unavailable");
    assert_eq!(meta.entailments.individuals, "unavailable");
    for (part, about) in [(Part::Types, "x"), (Part::Members, "A")] {
        let q = KeptQuery {
            part,
            about: Some(format!("{EX}{about}")),
            assertions: true,
            ..KeptQuery::default()
        };
        match ds.ontology().kept_classification(
            &OntologyRequest::default(),
            &q,
            &QueryOptions::default(),
        ) {
            Err(crate::Error::Component(c)) => {
                assert_eq!(c.code, "entailments-unavailable", "{}", c.message);
            }
            other => panic!("{part:?}: {other:?}"),
        }
    }
    assert_eq!(page(&ds, Part::Children, Some("B"), true), ["A"]);
}

#[test]
fn a_reflexive_chain_operand_entails_an_untold_inclusion() {
    let ds = Dataset::memory();
    ds.update(&format!(
        "{BASE} INSERT DATA {{
        :p a owl:ObjectProperty . :r a owl:ObjectProperty, owl:ReflexiveProperty .
        :s a owl:ObjectProperty . :r rdfs:subPropertyOf :s .
        :q a owl:ObjectProperty ; owl:propertyChainAxiom (:p :s) .
        :t a owl:ObjectProperty ; owl:propertyChainAxiom (:r :q) .
    }}"
    ))
    .unwrap();
    classify(&ds, false);
    assert_eq!(page(&ds, Part::ObjectParents, Some("p"), false), ["q"]);
    assert_eq!(page(&ds, Part::ObjectChildren, Some("t"), false), ["q"]);
}

#[test]
fn pinned_frame_support_checks_the_clause_and_authorized_revision() {
    use crate::access::{GraphAccess, Graphs};
    let ds = ds();
    ds.update(&format!(
        "{BASE} INSERT DATA {{ :D a owl:Class . :D owl:equivalentClass :A . }}"
    ))
    .unwrap();
    classify(&ds, false);
    let h = ds.ontology();
    let opts = QueryOptions::default();
    let mut req = OntologyRequest::default();
    let mut q = KeptQuery {
        part: Part::Parents,
        about: Some(format!("{EX}D")),
        limit: 1,
        ..Default::default()
    };
    let reply = h.kept_classification(&req, &q, &opts).unwrap();
    let id = reply.result.unwrap().result_id;
    q.result_id = Some(id);
    let goal = format!("{EX}B");
    assert!(h.justify_kept(&req, &q, &goal, &opts).is_err());
    req.at = Some(crate::history::At::Commit(reply.commit));
    let (_, support) = h.justify_kept(&req, &q, &goal, &opts).unwrap();
    assert_eq!(support.len(), 2, "{support:?}");
    assert!(support.iter().any(|a| a.starts_with("EquivalentClasses")));
    assert!(h.justify_kept(&req, &q, &format!("{EX}C"), &opts).is_err());
    let masked = QueryOptions {
        graphs: Some(Arc::new(GraphAccess::graphs(Graphs::All, Graphs::All))),
        ..Default::default()
    };
    assert!(h.justify_kept(&req, &q, &goal, &masked).is_err());
    q.result_id = Some(Uuid::new_v4());
    assert!(h.justify_kept(&req, &q, &goal, &opts).is_err());
    classify(&ds, true);
    let roots = page(&ds, Part::TypeRoots, None, true);
    assert!(roots.contains(&"A".to_string()) && roots.contains(&"C".to_string()));
    for (part, about, iri) in [
        (Part::Types, "x", "A"),
        (Part::DataParents, "years", "age"),
        (Part::ObjectEquivalents, "hasPart", "hasComponent"),
    ] {
        let mut q = KeptQuery {
            part,
            about: Some(format!("{EX}{about}")),
            assertions: true,
            ..Default::default()
        };
        q.result_id = Some(
            h.kept_classification(&req, &q, &opts)
                .unwrap()
                .result
                .unwrap()
                .result_id,
        );
        let (_, support) = h
            .justify_kept(&req, &q, &format!("{EX}{iri}"), &opts)
            .unwrap();
        assert_eq!(support.len(), 1);
    }
}

#[test]
fn reflexive_inverse_chain_operands_hold_in_both_orientations_after_reload() {
    for chain in [
        "[owl:inverseOf :r] :p",
        ":p [owl:inverseOf :r]",
        ":r :p",
        ":p :r",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open(dir.path()).unwrap();
        ds.update(&format!(
            "{BASE} INSERT DATA {{
            :p a owl:ObjectProperty . :r a owl:ObjectProperty, owl:ReflexiveProperty .
            :q a owl:ObjectProperty ; owl:propertyChainAxiom ({chain}) .
        }}"
        ))
        .unwrap();
        classify(&ds, false);
        let check = |ds: &Dataset| {
            assert_eq!(
                page(ds, Part::ObjectParents, Some("p"), false),
                ["q"],
                "{chain}"
            );
            assert_eq!(
                page(ds, Part::ObjectChildren, Some("q"), false),
                ["p"],
                "{chain}"
            );
        };
        check(&ds);
        drop(ds);
        check(&Dataset::open(dir.path()).unwrap());
    }
}

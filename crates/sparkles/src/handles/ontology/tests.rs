use super::*;
use crate::access::{GraphAccess, GraphRule, Graphs};
use sparkles_owl::{AxiomKind, Class, ClassExpression, Individual, ObjectProperty};

const PREFIXES: &str = "PREFIX : <http://ex.org/>
PREFIX owl: <http://www.w3.org/2002/07/owl#>
PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>
";

fn ex(local: &str) -> String {
    format!("http://ex.org/{local}")
}

fn class(local: &str) -> ClassExpression {
    ClassExpression::Class(Class::new(ex(local)))
}

fn dataset(body: &str) -> Dataset {
    let ds = Dataset::memory();
    ds.update(&format!("{PREFIXES} INSERT DATA {{ {body} }}"))
        .unwrap();
    ds
}

const BASE: &str = ":o a owl:Ontology .
    :A a owl:Class . :B a owl:Class . :C a owl:Class .
    :p a owl:ObjectProperty . :d a owl:DatatypeProperty .
    :A rdfs:subClassOf [ a owl:Restriction ; owl:onProperty :p ; owl:someValuesFrom :B ] .
    :a a :A . :a :p :b . :a :d 3 .";

fn some_ab() -> Axiom {
    Axiom::sub_class_of(
        class("A"),
        ClassExpression::some(ObjectProperty::new(ex("p")), class("B")),
    )
}

fn only(names: &[&str]) -> Arc<GraphAccess> {
    let g = Graphs::Only(GraphRule::new(names.iter().copied(), &[]));
    Arc::new(GraphAccess::graphs(g.clone(), g))
}

fn total(ds: &Dataset) -> u64 {
    ds.store().snapshot().count(Perm::Spo, &[]).unwrap()
}

fn opts() -> QueryOptions {
    QueryOptions::default()
}

#[test]
fn opens_the_terminology_and_streams_assertions() {
    let ds = dataset(BASE);
    let o = ds
        .ontology()
        .open(&OntologyRequest::default(), &opts())
        .unwrap();
    assert!(o.ontology.contains(&some_ab()));
    assert_eq!(o.ontology.header.iri.as_ref().unwrap().as_str(), ex("o"));
    // assertions stay in the store
    assert!(
        !o.ontology
            .axiom_set()
            .any(|a| a.axiom_type() == AxiomType::ClassAssertion)
    );
    let mut found = Vec::new();
    o.assertions(&opts(), |ax, _, _| {
        found.push(ax);
        Ok(true)
    })
    .unwrap();
    assert_eq!(found.len(), 3, "{found:?}");
    assert!(found.iter().all(Option::is_some));
    let s = o.summary();
    assert_eq!(s.axioms[&AxiomType::SubClassOf], 1);
    assert_eq!(s.entities[&EntityKind::Class], 3);
    assert_eq!(s.unmapped, 0);
}

#[test]
fn keeps_open_ontologies_until_a_commit() {
    let ds = dataset(BASE);
    let req = OntologyRequest::default();
    assert!(!ds.ontology().open(&req, &opts()).unwrap().cached);
    assert!(ds.ontology().open(&req, &opts()).unwrap().cached);
    ds.update(&format!("{PREFIXES} INSERT DATA {{ :D a owl:Class }}"))
        .unwrap();
    let o = ds.ontology().open(&req, &opts()).unwrap();
    assert!(!o.cached);
    assert!(
        o.ontology
            .contains(&Axiom::declaration(Entity::Class(Class::new(ex("D")))))
    );
}

#[test]
fn follows_imports_to_graphs() {
    let ds = Dataset::memory();
    ds.update(&format!(
        "{PREFIXES} INSERT DATA {{
            :o a owl:Ontology ; owl:imports <http://ex.org/g2> . :A a owl:Class .
            GRAPH <http://ex.org/g2> {{ <http://ex.org/g2> a owl:Ontology . :B a owl:Class . :A rdfs:subClassOf :B . }}
        }}"
    ))
    .unwrap();
    let o = ds
        .ontology()
        .open(&OntologyRequest::default(), &opts())
        .unwrap();
    assert_eq!(o.graphs.len(), 2);
    assert!(
        o.ontology
            .contains(&Axiom::sub_class_of(class("A"), class("B")))
    );
    let o = ds
        .ontology()
        .open(
            &OntologyRequest {
                imports: ImportMode::None,
                ..Default::default()
            },
            &opts(),
        )
        .unwrap();
    assert_eq!(o.graphs.len(), 1);
    assert!(
        !o.ontology
            .contains(&Axiom::sub_class_of(class("A"), class("B")))
    );
}

#[test]
fn reads_only_the_graphs_the_caller_may_read() {
    let ds = Dataset::memory();
    ds.update(&format!(
        "{PREFIXES} INSERT DATA {{
            GRAPH :open {{ :o a owl:Ontology ; owl:imports :secret . :A a owl:Class . }}
            GRAPH :secret {{ :secret a owl:Ontology . :B a owl:Class . :A rdfs:subClassOf :B . }}
        }}"
    ))
    .unwrap();
    let req = OntologyRequest {
        graphs: vec![GraphRef::Named(ex("open"))],
        ..Default::default()
    };
    let all = ds.ontology().open(&req, &opts()).unwrap();
    assert!(
        all.ontology
            .contains(&Axiom::sub_class_of(class("A"), class("B")))
    );
    let mut limited = opts();
    limited.graphs = Some(only(&["http://ex.org/open"]));
    let o = ds.ontology().open(&req, &limited).unwrap();
    assert!(
        !o.ontology
            .contains(&Axiom::sub_class_of(class("A"), class("B")))
    );
    assert!(!o.cached);
}

#[test]
fn removes_an_axiom_with_its_structure() {
    // spec F21 A3: add then remove restores the graph
    let ds = dataset(BASE);
    let before = total(&ds);
    let req = OntologyRequest::default();
    let added = Axiom::sub_class_of(
        class("C"),
        ClassExpression::and([
            class("A"),
            ClassExpression::all(ObjectProperty::new(ex("p")), class("B")),
        ]),
    );
    let e = ds
        .ontology()
        .edit(
            &req,
            &EditRequest {
                add: vec![added.clone()],
                ..Default::default()
            },
            &opts(),
        )
        .unwrap();
    assert_eq!((e.added, e.present, e.declared.len()), (1, 0, 0));
    assert!(e.inserted > 4);
    assert!(
        ds.ontology()
            .open(&req, &opts())
            .unwrap()
            .ontology
            .contains(&added)
    );
    let e = ds
        .ontology()
        .edit(
            &req,
            &EditRequest {
                remove: vec![added.clone()],
                ..Default::default()
            },
            &opts(),
        )
        .unwrap();
    assert_eq!((e.removed, e.kept), (1, 0));
    assert_eq!(total(&ds), before);
}

#[test]
fn keeps_shared_structures() {
    let ds = dataset(
        ":o a owl:Ontology . :A a owl:Class . :B a owl:Class . :C a owl:Class . :p a owl:ObjectProperty .
         _:r a owl:Restriction ; owl:onProperty :p ; owl:someValuesFrom :B .
         :A rdfs:subClassOf _:r . :C rdfs:subClassOf _:r .",
    );
    let req = OntologyRequest::default();
    let e = ds
        .ontology()
        .edit(
            &req,
            &EditRequest {
                remove: vec![some_ab()],
                ..Default::default()
            },
            &opts(),
        )
        .unwrap();
    assert_eq!(e.removed, 1);
    assert_eq!(e.deleted, 1);
    let o = ds.ontology().open(&req, &opts()).unwrap();
    assert!(o.ontology.contains(&Axiom::sub_class_of(
        class("C"),
        ClassExpression::some(ObjectProperty::new(ex("p")), class("B"))
    )));
    assert!(o.ontology.unmapped.is_empty());
}

#[test]
fn adds_declarations_and_reports_present_and_absent() {
    let ds = dataset(BASE);
    let req = OntologyRequest::default();
    let new = Axiom::sub_class_of(class("New"), class("A"));
    let assertion = Axiom::new(AxiomKind::ObjectPropertyAssertion(
        ObjectProperty::new(ex("p")).into(),
        Individual::named(ex("a")),
        Individual::named(ex("b")),
    ));
    let e = ds
        .ontology()
        .edit(
            &req,
            &EditRequest {
                add: vec![new.clone(), some_ab(), assertion.clone()],
                remove: vec![Axiom::sub_class_of(class("B"), class("C"))],
                ..Default::default()
            },
            &opts(),
        )
        .unwrap();
    assert_eq!(e.present, 2);
    assert_eq!(e.declared, vec![Entity::Class(Class::new(ex("New")))]);
    assert_eq!(e.added, 2);
    assert_eq!(e.absent.len(), 1);
    // an assertion the store holds is removed as one triple
    let e = ds
        .ontology()
        .edit(
            &req,
            &EditRequest {
                remove: vec![assertion],
                ..Default::default()
            },
            &opts(),
        )
        .unwrap();
    assert_eq!((e.removed, e.deleted), (1, 1));
    // an added axiom must be well formed
    let bad = Axiom::new(AxiomKind::DisjointClasses([class("A")].into()));
    assert!(
        ds.ontology()
            .edit(
                &req,
                &EditRequest {
                    add: vec![bad],
                    ..Default::default()
                },
                &opts()
            )
            .is_err()
    );
}

#[test]
fn edits_refuse_unwritable_graphs() {
    let ds = dataset(BASE);
    let mut limited = opts();
    limited.graphs = Some(only(&["http://ex.org/elsewhere"]));
    let r = ds.ontology().edit(
        &OntologyRequest::default(),
        &EditRequest {
            add: vec![Axiom::sub_class_of(class("B"), class("C"))],
            ..Default::default()
        },
        &limited,
    );
    assert!(r.is_err());
}

#[test]
fn checks_profiles_with_assertions() {
    let ds = dataset(BASE);
    let req = OntologyRequest::default();
    let r = ds
        .ontology()
        .check(
            &req,
            &CheckRequest {
                profiles: vec![Profile::El, Profile::Ql, Profile::Rl, Profile::Dl],
                ..Default::default()
            },
            &opts(),
        )
        .unwrap();
    let conforms: Vec<bool> = r.iter().map(|r| r.conforms).collect();
    // the existential superclass is outside RL
    assert_eq!(conforms, [true, true, false, true]);
    // an undeclared property in an assertion is outside DL in a strict read
    ds.update(&format!("{PREFIXES} INSERT DATA {{ :a :undeclared :b }}"))
        .unwrap();
    let strict = OntologyRequest {
        mode: Mode::Strict,
        ..Default::default()
    };
    let r = ds
        .ontology()
        .check(&strict, &CheckRequest::default(), &opts())
        .unwrap();
    assert!(!r[0].conforms);
    let r = ds
        .ontology()
        .check(
            &strict,
            &CheckRequest {
                assertions: false,
                ..Default::default()
            },
            &opts(),
        )
        .unwrap();
    assert!(r[0].conforms);
}

#[test]
fn parses_lists() {
    assert_eq!(
        parse_profiles("el, dl").unwrap(),
        [Profile::El, Profile::Dl]
    );
    assert_eq!(parse_profiles("all").unwrap().len(), 4);
    assert!(parse_profiles("xl").is_err());
    assert_eq!(parse_axiom_types("SubClassOf").unwrap().len(), 1);
    assert!(parse_axiom_types("Nope").is_err());
}

#[test]
fn removes_an_entity() {
    let ds = dataset(BASE);
    let req = OntologyRequest::default();
    let e = ds
        .ontology()
        .remove_entity(&req, &ex("B"), &opts())
        .unwrap();
    // the declaration and the restriction axiom
    assert_eq!(e.removed, 2, "{:?}", e.absent);
    let o = ds.ontology().open(&req, &opts()).unwrap();
    assert!(!o.ontology.axiom_set().any(|a| a.mentions(&ex("B"))));
    assert!(o.ontology.unmapped.is_empty());
    // an assertion about an individual goes too
    let e = ds
        .ontology()
        .remove_entity(&req, &ex("a"), &opts())
        .unwrap();
    assert_eq!(e.removed, 3);
    let none = ds
        .ontology()
        .remove_entity(&req, &ex("nobody"), &opts())
        .unwrap();
    assert_eq!(none.removed, 0);
}

// ---- review regressions ----------------------------------------------------------

/// A caller from whom triples with predicate `p` are hidden.
pub(super) fn hiding(p: &str) -> QueryOptions {
    use crate::access::triples::{Caller, Limits, Protection, Rule, TripleRules};
    QueryOptions {
        graphs: Some(Arc::new(GraphAccess::with_triples(
            Graphs::All,
            Graphs::All,
            TripleRules {
                rules: vec![Rule {
                    protection: Arc::new(Protection {
                        name: "hidden".into(),
                        predicates: Some(vec![p.into()]),
                        classes: None,
                        subclasses: false,
                        graphs: None,
                        pattern: None,
                        prefixes: Default::default(),
                        hide_inferences: false,
                    }),
                    read: Graphs::none(),
                    write: Graphs::none(),
                }],
                caller: Caller::default(),
                limits: Limits::default(),
            },
        ))),
        ..Default::default()
    }
}

fn assertion(p: &str, a: &str, b: &str) -> Axiom {
    AxiomKind::ObjectPropertyAssertion(
        sparkles_owl::ObjectPropertyExpression::Property(ObjectProperty::new(ex(p))),
        Individual::named(ex(a)),
        Individual::named(ex(b)),
    )
    .into()
}

#[test]
fn hidden_assertions_are_neither_present_nor_written() {
    let ds = dataset(BASE);
    let caller = hiding(&ex("p"));
    let req = OntologyRequest::default();
    let edit = |ax: Axiom| {
        ds.ontology().edit(
            &req,
            &EditRequest {
                add: vec![ax],
                ..Default::default()
            },
            &caller,
        )
    };
    // the stored :a :p :b and an absent :a :p :c answer alike
    let existing = edit(assertion("p", "a", "b"));
    let absent = edit(assertion("p", "a", "c"));
    assert!(existing.is_err(), "{existing:?}");
    assert!(absent.is_err(), "{absent:?}");
    assert_eq!(
        std::mem::discriminant(&existing.unwrap_err()),
        std::mem::discriminant(&absent.unwrap_err())
    );
}

#[test]
fn hidden_imports_are_not_followed() {
    let ds = Dataset::memory();
    ds.update(&format!(
        "{PREFIXES} INSERT DATA {{
            GRAPH :open {{ :o a owl:Ontology ; owl:imports :other . :A a owl:Class . }}
            GRAPH :other {{ :other a owl:Ontology . :B a owl:Class . :A rdfs:subClassOf :B . }}
        }}"
    ))
    .unwrap();
    let req = OntologyRequest {
        graphs: vec![GraphRef::Named(ex("open"))],
        ..Default::default()
    };
    let o = ds
        .ontology()
        .open(&req, &hiding("http://www.w3.org/2002/07/owl#imports"))
        .unwrap();
    assert_eq!(o.graphs.len(), 1, "{:?}", o.graphs);
    assert!(o.imports.is_empty(), "{:?}", o.imports);
    assert!(
        !o.ontology
            .contains(&Axiom::sub_class_of(class("A"), class("B")))
    );
}

#[test]
fn unreadable_references_do_not_keep_structures() {
    let ds = Dataset::memory();
    ds.update(&format!(
        "{PREFIXES} INSERT DATA {{
            GRAPH :open {{ :o a owl:Ontology . :A a owl:Class . :B a owl:Class .
                :p a owl:ObjectProperty .
                :A rdfs:subClassOf _:r . _:r a owl:Restriction ; owl:onProperty :p ;
                    owl:someValuesFrom :B . }}
            GRAPH :secret {{ :x :points _:r . }}
        }}"
    ))
    .unwrap();
    let req = OntologyRequest {
        graphs: vec![GraphRef::Named(ex("open"))],
        ..Default::default()
    };
    let mut limited = opts();
    limited.graphs = Some(only(&["http://ex.org/open"]));
    let e = ds
        .ontology()
        .edit(
            &req,
            &EditRequest {
                remove: vec![some_ab()],
                ..Default::default()
            },
            &limited,
        )
        .unwrap();
    assert_eq!((e.removed, e.kept, e.deleted), (1, 0, 4), "{e:?}");
}

#[test]
fn annotated_assertions_round_trip() {
    let ds = dataset(BASE);
    let req = OntologyRequest::default();
    let note = sparkles_owl::Annotation::new(
        sparkles_owl::AnnotationProperty::new(vocab::RDFS_COMMENT),
        sparkles_owl::AnnotationValue::Literal(sparkles_owl::Literal(
            oxrdf::Literal::new_simple_literal("seen"),
        )),
    );
    let mut ca: Axiom = AxiomKind::ClassAssertion(class("B"), Individual::named(ex("c"))).into();
    ca.annotations.insert(note.clone());
    let mut pa = assertion("p", "c", "a");
    pa.annotations.insert(note);
    let start = total(&ds);
    ds.ontology()
        .edit(
            &req,
            &EditRequest {
                add: vec![ca.clone(), pa.clone()],
                ..Default::default()
            },
            &opts(),
        )
        .unwrap();
    let o = ds.ontology().open(&req, &opts()).unwrap();
    assert!(o.ontology.contains(&ca), "{:?}", o.ontology.diagnostics);
    assert!(o.ontology.contains(&pa));
    let mut streamed = Vec::new();
    o.assertions(&opts(), |ax, _, _| {
        streamed.push(ax);
        Ok(true)
    })
    .unwrap();
    // the main triples of the annotated assertions are read with their annotations
    assert_eq!(streamed.len(), 3, "{streamed:?}");
    let before = total(&ds);
    let e = ds
        .ontology()
        .edit(
            &req,
            &EditRequest {
                remove: vec![ca, pa],
                ..Default::default()
            },
            &opts(),
        )
        .unwrap();
    assert_eq!(e.removed, 2, "{e:?}");
    assert_eq!(total(&ds), before - e.deleted as u64);
    assert_eq!(total(&ds), start);
}

#[test]
fn removes_the_main_triple_of_a_shared_subject() {
    let ds = dataset(
        ":o a owl:Ontology . :A a owl:Class . :B a owl:Class . :C a owl:Class . :D a owl:Class .
         _:x a owl:Class ; owl:intersectionOf ( :A :B ) ; rdfs:subClassOf :C .
         :D rdfs:subClassOf _:x .",
    );
    let req = OntologyRequest::default();
    let ab = ClassExpression::and([class("A"), class("B")]);
    let e = ds
        .ontology()
        .edit(
            &req,
            &EditRequest {
                remove: vec![Axiom::sub_class_of(ab.clone(), class("C"))],
                ..Default::default()
            },
            &opts(),
        )
        .unwrap();
    assert_eq!(e.removed, 1);
    let o = ds.ontology().open(&req, &opts()).unwrap();
    assert!(
        !o.ontology
            .contains(&Axiom::sub_class_of(ab.clone(), class("C")))
    );
    assert!(o.ontology.contains(&Axiom::sub_class_of(class("D"), ab)));
}

#[test]
fn removals_leave_imported_graphs_unless_named() {
    let ds = Dataset::memory();
    ds.update(&format!(
        "{PREFIXES} INSERT DATA {{
            GRAPH :local {{ :o a owl:Ontology ; owl:imports :lib . :A a owl:Class . }}
            GRAPH :lib {{ :lib a owl:Ontology . :B a owl:Class . :A rdfs:subClassOf :B . }}
        }}"
    ))
    .unwrap();
    let req = OntologyRequest {
        graphs: vec![GraphRef::Named(ex("local"))],
        ..Default::default()
    };
    let ab = Axiom::sub_class_of(class("A"), class("B"));
    let remove = |graph: Option<GraphRef>| {
        ds.ontology().edit(
            &req,
            &EditRequest {
                remove: vec![ab.clone()],
                graph,
                ..Default::default()
            },
            &opts(),
        )
    };
    let r = remove(None);
    assert!(matches!(r, Err(Error::Invalid(_))), "{r:?}");
    assert!(
        ds.ontology()
            .open(&req, &opts())
            .unwrap()
            .ontology
            .contains(&ab)
    );
    let e = remove(Some(GraphRef::Named(ex("lib")))).unwrap();
    assert_eq!(e.removed, 1);
    assert!(
        !ds.ontology()
            .open(&req, &opts())
            .unwrap()
            .ontology
            .contains(&ab)
    );
}

#[test]
fn n_ary_axioms_match_their_pairwise_triples() {
    let ds = dataset(BASE);
    let req = OntologyRequest::default();
    let before = total(&ds);
    let eq: Axiom =
        AxiomKind::EquivalentClasses([class("A"), class("B"), class("C")].into_iter().collect())
            .into();
    let inv: Axiom = AxiomKind::ObjectPropertyAssertion(
        sparkles_owl::ObjectPropertyExpression::InverseOf(ObjectProperty::new(ex("p"))),
        Individual::named(ex("b")),
        Individual::named(ex("a")),
    )
    .into();
    let e = ds
        .ontology()
        .edit(
            &req,
            &EditRequest {
                add: vec![eq.clone(), inv.clone()],
                ..Default::default()
            },
            &opts(),
        )
        .unwrap();
    // `:a :p :b` is BASE's
    assert_eq!((e.added, e.present), (1, 1), "{e:?}");
    let e = ds
        .ontology()
        .edit(
            &req,
            &EditRequest {
                remove: vec![eq],
                ..Default::default()
            },
            &opts(),
        )
        .unwrap();
    assert_eq!((e.removed, e.absent.len()), (1, 0), "{e:?}");
    assert_eq!(total(&ds), before);
}

#[test]
fn a_stopped_stream_stops() {
    let ds = dataset(BASE);
    let o = ds
        .ontology()
        .open(&OntologyRequest::default(), &opts())
        .unwrap();
    let mut n = 0;
    o.assertions(&opts(), |_, _, _| {
        n += 1;
        Ok(false)
    })
    .unwrap();
    assert_eq!(n, 1);
}

fn local_and_lib(local: &str, lib: &str) -> (Dataset, OntologyRequest) {
    let ds = Dataset::memory();
    ds.update(&format!(
        "{PREFIXES} INSERT DATA {{
            GRAPH :local {{ :o a owl:Ontology ; owl:imports :lib . {local} }}
            GRAPH :lib {{ :lib a owl:Ontology . {lib} }}
        }}"
    ))
    .unwrap();
    let req = OntologyRequest {
        graphs: vec![GraphRef::Named(ex("local"))],
        ..Default::default()
    };
    (ds, req)
}

fn remove_one(ds: &Dataset, req: &OntologyRequest, ax: Axiom) -> Result<EditOutcome> {
    ds.ontology().edit(
        req,
        &EditRequest {
            remove: vec![ax],
            ..Default::default()
        },
        &opts(),
    )
}

#[test]
fn a_repeated_graph_does_not_widen_the_removal_scope() {
    let (ds, mut req) = local_and_lib(
        ":A a owl:Class .",
        ":B a owl:Class . :A rdfs:subClassOf :B .",
    );
    req.graphs = vec![GraphRef::Named(ex("local")), GraphRef::Named(ex("local"))];
    let r = remove_one(&ds, &req, Axiom::sub_class_of(class("A"), class("B")));
    assert!(matches!(r, Err(Error::Invalid(_))), "{r:?}");
}

#[test]
fn a_reification_in_an_imported_graph_is_refused() {
    let (ds, req) = local_and_lib(
        ":p a owl:ObjectProperty . :a :p :b .",
        "[] a owl:Axiom ; owl:annotatedSource :a ; owl:annotatedProperty :p ;
            owl:annotatedTarget :b ; rdfs:comment \"from lib\" .",
    );
    let before = total(&ds);
    let o = ds.ontology().open(&req, &opts()).unwrap();
    let annotated = o
        .ontology
        .axiom_set()
        .find(|a| a.axiom_type() == AxiomType::ObjectPropertyAssertion)
        .cloned()
        .expect("the annotated assertion");
    let r = remove_one(&ds, &req, annotated);
    assert!(matches!(r, Err(Error::Invalid(_))), "{r:?}");
    assert_eq!(total(&ds), before);
}

#[test]
fn imported_assertions_are_refused_not_absent() {
    let (ds, req) = local_and_lib(
        ":p a owl:ObjectProperty . :A a owl:Class .",
        ":a :p :b . :a a :A .",
    );
    for ax in [
        assertion("p", "a", "b"),
        AxiomKind::ClassAssertion(class("A"), Individual::named(ex("a"))).into(),
    ] {
        let r = remove_one(&ds, &req, ax);
        assert!(matches!(r, Err(Error::Invalid(_))), "{r:?}");
    }
}

#[test]
fn additions_see_the_removals_of_the_same_edit() {
    let ds = dataset(
        ":o a owl:Ontology . :A a owl:Class . :B a owl:Class . :C a owl:Class .
         :A owl:equivalentClass :B . :B owl:equivalentClass :C .",
    );
    let req = OntologyRequest::default();
    let abc: Axiom =
        AxiomKind::EquivalentClasses([class("A"), class("B"), class("C")].into_iter().collect())
            .into();
    let ab: Axiom =
        AxiomKind::EquivalentClasses([class("A"), class("B")].into_iter().collect()).into();
    let e = ds
        .ontology()
        .edit(
            &req,
            &EditRequest {
                remove: vec![abc],
                add: vec![ab.clone()],
                ..Default::default()
            },
            &opts(),
        )
        .unwrap();
    assert_eq!((e.removed, e.added, e.present), (1, 1, 0), "{e:?}");
    let o = ds.ontology().open(&req, &opts()).unwrap();
    assert!(o.ontology.contains(&ab));
}

#[test]
fn shared_forms_keep_their_own_results() {
    let ds = dataset(BASE);
    let req = OntologyRequest::default();
    let ab: Axiom =
        AxiomKind::EquivalentClasses([class("A"), class("B")].into_iter().collect()).into();
    let abc: Axiom =
        AxiomKind::EquivalentClasses([class("A"), class("B"), class("C")].into_iter().collect())
            .into();
    let e = ds
        .ontology()
        .edit(
            &req,
            &EditRequest {
                remove: vec![ab, abc],
                ..Default::default()
            },
            &opts(),
        )
        .unwrap();
    assert_eq!((e.removed, e.absent.len()), (0, 2), "{e:?}");
}

#[test]
fn an_imported_copy_survives_a_local_removal() {
    let (ds, req) = local_and_lib(
        ":A a owl:Class . :B a owl:Class . :C a owl:Class .
         :A owl:equivalentClass :B . :B owl:equivalentClass :C .",
        ":A owl:equivalentClass :B .",
    );
    let abc: Axiom =
        AxiomKind::EquivalentClasses([class("A"), class("B"), class("C")].into_iter().collect())
            .into();
    let ab: Axiom =
        AxiomKind::EquivalentClasses([class("A"), class("B")].into_iter().collect()).into();
    let e = ds
        .ontology()
        .edit(
            &req,
            &EditRequest {
                remove: vec![abc],
                add: vec![ab],
                ..Default::default()
            },
            &opts(),
        )
        .unwrap();
    assert_eq!((e.removed, e.added, e.present), (1, 0, 1), "{e:?}");
}

/// A dataset on disk, whose history the store's diff reads, with `body` inserted.
fn on_disk(body: &str) -> (tempfile::TempDir, Dataset) {
    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path()).unwrap();
    if !body.is_empty() {
        ds.update(&format!("{PREFIXES} INSERT DATA {{ {body} }}"))
            .unwrap();
    }
    (dir, ds)
}

/// The head, with its state held: an in-memory dataset keeps the states its snapshots
/// hold.
fn head(ds: &Dataset) -> (At, Arc<Snapshot>) {
    let s = ds.store().snapshot();
    (At::Commit(s.commit), s)
}

fn rendered(changes: &[AxiomChange]) -> Vec<String> {
    changes.iter().map(|c| c.axiom.to_string()).collect()
}

#[test]
fn diffs_axioms_between_commits() {
    let (_dir, ds) = on_disk(BASE);
    let req = OntologyRequest::default();
    let (c0, _c0) = head(&ds);
    let new = Axiom::sub_class_of(class("C"), class("A"))
        .annotated(sparkles_owl::Annotation::comment("why"));
    ds.ontology()
        .edit(
            &req,
            &EditRequest {
                add: vec![new.clone()],
                remove: vec![some_ab()],
                ..Default::default()
            },
            &opts(),
        )
        .unwrap();
    let (c1, _c1) = head(&ds);
    let d = ds.ontology().diff(&req, &c0, &c1, false, &opts()).unwrap();
    assert_eq!(rendered(&d.added), [new.to_string()]);
    assert_eq!(rendered(&d.removed), [some_ab().to_string()]);
    assert_eq!(d.added[0].graph, "default");
    assert!(d.changed_quads > 0);
    // in the other order the sides swap
    let back = ds.ontology().diff(&req, &c1, &c0, false, &opts()).unwrap();
    assert_eq!(rendered(&back.removed), [new.to_string()]);
    // spec F21 A3: adding then removing leaves no difference
    ds.ontology()
        .edit(
            &req,
            &EditRequest {
                add: vec![some_ab()],
                remove: vec![new],
                ..Default::default()
            },
            &opts(),
        )
        .unwrap();
    let (h0, _h0) = head(&ds);
    let d = ds.ontology().diff(&req, &c0, &h0, true, &opts()).unwrap();
    assert!(d.added.is_empty() && d.removed.is_empty(), "{d:?}");
    // a change in a graph the ontology does not read opens nothing
    let (c2, _c2) = head(&ds);
    ds.update(
        "INSERT DATA { GRAPH <http://ex.org/other> { <http://ex.org/x> <http://ex.org/y> 1 } }",
    )
    .unwrap();
    let (h1, _h1) = head(&ds);
    let d = ds.ontology().diff(&req, &c2, &h1, true, &opts()).unwrap();
    assert_eq!(d.changed_quads, 0);
    assert!(d.added.is_empty() && d.removed.is_empty());
}

#[test]
fn diffs_assertions_by_their_triples() {
    let (_dir, ds) = on_disk(BASE);
    let req = OntologyRequest::default();
    let (c0, _c0) = head(&ds);
    ds.update(&format!(
        "{PREFIXES} DELETE DATA {{ :a :p :b }} ; INSERT DATA {{ :a :p :c }}"
    ))
    .unwrap();
    let (c1, _c1) = head(&ds);
    let d = ds.ontology().diff(&req, &c0, &c1, true, &opts()).unwrap();
    assert_eq!(rendered(&d.added), [assertion("p", "a", "c").to_string()]);
    assert_eq!(rendered(&d.removed), [assertion("p", "a", "b").to_string()]);
    // without assertions only the terminology is compared
    let d = ds.ontology().diff(&req, &c0, &c1, false, &opts()).unwrap();
    assert!(d.added.is_empty() && d.removed.is_empty());
    // an assertion that loses its annotation keeps its triple: the annotated axiom
    // goes and the plain one comes
    let noted = assertion("p", "a", "c").annotated(sparkles_owl::Annotation::comment("seen"));
    ds.ontology()
        .edit(
            &req,
            &EditRequest {
                add: vec![noted.clone()],
                ..Default::default()
            },
            &opts(),
        )
        .unwrap();
    let (c2, _c2) = head(&ds);
    let d = ds.ontology().diff(&req, &c1, &c2, true, &opts()).unwrap();
    assert_eq!(rendered(&d.added), [noted.to_string()]);
    assert_eq!(rendered(&d.removed), [assertion("p", "a", "c").to_string()]);
    let d = ds.ontology().diff(&req, &c2, &c1, true, &opts()).unwrap();
    assert_eq!(rendered(&d.removed), [noted.to_string()]);
    assert_eq!(rendered(&d.added), [assertion("p", "a", "c").to_string()]);
}

#[test]
fn diffs_only_what_the_caller_reads() {
    let (_dir, ds) = on_disk("");
    ds.update(&format!(
        "{PREFIXES} INSERT DATA {{ GRAPH :pub {{ :o a owl:Ontology . :A a owl:Class }} GRAPH :secret {{ :S a owl:Class }} }}"
    ))
    .unwrap();
    let (c0, _c0) = head(&ds);
    ds.update(&format!(
        "{PREFIXES} INSERT DATA {{ GRAPH :pub {{ :B a owl:Class }} GRAPH :secret {{ :T a owl:Class }} }}"
    ))
    .unwrap();
    let req = OntologyRequest {
        graphs: vec![GraphRef::Named(ex("pub")), GraphRef::Named(ex("secret"))],
        ..Default::default()
    };
    let o = QueryOptions {
        graphs: Some(only(&[&ex("pub")])),
        ..Default::default()
    };
    let (h2, _h2) = head(&ds);
    let d = ds.ontology().diff(&req, &c0, &h2, true, &o).unwrap();
    assert_eq!(
        rendered(&d.added),
        ["Declaration(Class(<http://ex.org/B>))"]
    );
    assert!(d.removed.is_empty());
}

#[test]
fn diffs_annotations_of_reversed_equalities() {
    let (_dir, ds) = on_disk(&format!("{BASE} :b owl:sameAs :a ."));
    let req = OntologyRequest::default();
    let (c0, _k0) = head(&ds);
    let plain: Axiom =
        AxiomKind::SameIndividual([Individual::named(ex("a")), Individual::named(ex("b"))].into())
            .into();
    let noted = plain
        .clone()
        .annotated(sparkles_owl::Annotation::comment("same"));
    ds.ontology()
        .edit(
            &req,
            &EditRequest {
                add: vec![noted.clone()],
                ..Default::default()
            },
            &opts(),
        )
        .unwrap();
    let (c1, _k1) = head(&ds);
    let d = ds.ontology().diff(&req, &c0, &c1, true, &opts()).unwrap();
    assert_eq!(rendered(&d.added), [noted.to_string()], "{d:?}");
    assert_eq!(rendered(&d.removed), [plain.to_string()], "{d:?}");
}

fn materialize(
    ds: &Dataset,
    profile: sparkles_reasoner::Profile,
) -> crate::reasoning::ReasonOutcome {
    ds.reasoning()
        .run(&crate::reasoning::ReasonRequest {
            profile,
            ..Default::default()
        })
        .unwrap()
}

fn inferred() -> OntologyRequest {
    OntologyRequest {
        inferences: true,
        ..Default::default()
    }
}

/// spec F21 §7: an inferred view reads the materialized closure while it is fresh,
/// says when it is stale, and reads the asserted axioms only without a materialization.
#[test]
fn inferred_views_read_the_materialized_closure() {
    let ds = dataset(
        ":o a owl:Ontology . :A a owl:Class . :B a owl:Class . :C a owl:Class .
        :A rdfs:subClassOf :B . :B rdfs:subClassOf :C .",
    );
    let a_c = Axiom::sub_class_of(class("A"), class("C"));
    // no materialization: the asserted axioms, and no inferences read
    let o = ds.ontology().open(&inferred(), &opts()).unwrap();
    assert!(o.inferences.is_none());
    assert!(!o.ontology.contains(&a_c));
    materialize(&ds, sparkles_reasoner::Profile::Rdfs);
    // asserted only unless asked
    let o = ds
        .ontology()
        .open(&OntologyRequest::default(), &opts())
        .unwrap();
    assert!(!o.ontology.contains(&a_c));
    assert!(o.inferences.is_none());
    let o = ds.ontology().open(&inferred(), &opts()).unwrap();
    assert!(o.ontology.contains(&a_c), "the closure is read");
    let i = o.inferences.clone().expect("inferences read");
    assert_eq!(i.profile, "rdfs");
    assert_eq!(i.stale, Some(false));
    assert_eq!(o.graph_name(i.graph), INFERRED_GRAPH);
    let origins: Vec<&str> = o
        .ontology
        .axioms
        .iter()
        .find(|(a, _)| **a == a_c)
        .map(|(_, g)| g.iter().map(|x| o.graph_name(x.graph)).collect())
        .unwrap();
    assert_eq!(origins, vec![INFERRED_GRAPH]);
    // a later change to the default graph makes the view stale
    ds.update(&format!("{PREFIXES} INSERT DATA {{ :D a owl:Class }}"))
        .unwrap();
    let o = ds.ontology().open(&inferred(), &opts()).unwrap();
    let i = o.inferences.expect("inferences read");
    assert_eq!(i.stale, Some(true));
    assert_eq!(i.commits_since, Some(1));
    // the JSON form says what was read
    let j = wire::call(
        &ds,
        "summary",
        &serde_json::json!({"inferences": true}),
        &opts(),
    )
    .unwrap();
    assert_eq!(j["inferences"]["included"], true, "{j}");
    assert_eq!(j["inferences"]["stale"], true, "{j}");
    // edits and diffs read the asserted axioms only
    let edit = EditRequest {
        add: vec![a_c.clone()],
        ..Default::default()
    };
    assert!(matches!(
        ds.ontology().edit(&inferred(), &edit, &opts()),
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        ds.ontology()
            .diff(&inferred(), &At::Commit(1), &At::Head, false, &opts()),
        Err(Error::Invalid(_))
    ));
}

/// An inferred view through a view that hides the inferred graph reads no inferences.
#[test]
fn inferred_views_follow_the_callers_view() {
    let ds = dataset(
        ":A a owl:Class . :B a owl:Class . :C a owl:Class .
        :A rdfs:subClassOf :B . :B rdfs:subClassOf :C .",
    );
    materialize(&ds, sparkles_reasoner::Profile::Rdfs);
    let hidden = QueryOptions {
        graphs: Some(only(&["default"])),
        ..Default::default()
    };
    let o = ds.ontology().open(&inferred(), &hidden).unwrap();
    assert!(o.inferences.is_none());
    assert!(
        !o.ontology
            .contains(&Axiom::sub_class_of(class("A"), class("C")))
    );
}

/// spec F21 A10: an OWL 2 RL run over a `DisjointUnion` completes and warns that one
/// axiom is outside OWL 2 RL; an RDFS run does not check.
#[test]
fn owl_rl_runs_warn_about_axioms_outside_rl() {
    let ds = dataset(
        ":o a owl:Ontology . :A a owl:Class . :B a owl:Class . :C a owl:Class .
        :A owl:disjointUnionOf ( :B :C ) . :x a :B .",
    );
    let out = materialize(&ds, sparkles_reasoner::Profile::OwlRl);
    let w: Vec<&String> = out
        .record
        .warnings
        .iter()
        .filter(|w| w.contains("outside OWL 2 RL"))
        .collect();
    assert_eq!(w.len(), 1, "{:?}", out.record.warnings);
    assert!(w[0].starts_with("1 axiom is outside OWL 2 RL"), "{}", w[0]);
    assert!(w[0].contains("DisjointUnion("), "{}", w[0]);
    assert!(out.report.warnings.contains(w[0]));
    let rdfs = materialize(&ds, sparkles_reasoner::Profile::Rdfs);
    assert!(
        !rdfs.record.warnings.iter().any(|w| w.contains("OWL 2 RL")),
        "{:?}",
        rdfs.record.warnings
    );
}

/// The warnings check the state the run reads under the writer lock: an axiom that a
/// commit adds after the run starts, before it takes the lock, is checked too.
#[test]
fn owl_rl_warnings_check_the_state_the_run_reads() {
    let ds = dataset(":o a owl:Ontology . :A a owl:Class . :B a owl:Class . :C a owl:Class .");
    let writer = ds.clone();
    let wrote = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let w = wrote.clone();
    let ctl = crate::task::Control {
        progress: crate::task::Progress::new(move |_, msg| {
            if msg == "loading triples" && !w.swap(true, std::sync::atomic::Ordering::SeqCst) {
                writer
                    .update(&format!(
                        "{PREFIXES} INSERT DATA {{ :A owl:disjointUnionOf ( :B :C ) . }}"
                    ))
                    .unwrap();
            }
        }),
        ..crate::task::Control::none()
    };
    let out = ds
        .reasoning()
        .run_with(
            &crate::reasoning::ReasonRequest {
                profile: sparkles_reasoner::Profile::OwlRl,
                ..Default::default()
            },
            &ctl,
        )
        .unwrap();
    assert!(wrote.load(std::sync::atomic::Ordering::SeqCst));
    assert!(
        out.report
            .warnings
            .iter()
            .any(|w| w.starts_with("1 axiom is outside OWL 2 RL")),
        "{:?}",
        out.report.warnings
    );
}

fn rl(ds: &Dataset) -> Vec<String> {
    let store = ds.store();
    rl_warnings(
        &store.snapshot(),
        &store.prefixes(),
        &Default::default(),
        &opts(),
    )
    .unwrap()
}

#[test]
fn owl_rl_warnings_count_a_complement_chain_at_the_reader_limit() {
    let mut body = String::from(":A a owl:Class . :B a owl:Class . :A rdfs:subClassOf _:n0 . ");
    for n in 0..sparkles_owl::read::MAX_NESTING {
        let next = if n + 1 == sparkles_owl::read::MAX_NESTING {
            ":B".to_string()
        } else {
            format!("_:n{}", n + 1)
        };
        body.push_str(&format!("_:n{n} a owl:Class ; owl:complementOf {next} . "));
    }
    let warnings = rl(&dataset(&body));
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(
        warnings[0].starts_with("1 axiom is outside OWL 2 RL"),
        "{warnings:?}"
    );
    assert!(warnings[0].contains("SubClassOf("));
    assert!(warnings[0].contains("not allowed as a subclass expression"));
}

/// spec F21 §7: the subset covers property chains and keys of every length, so an
/// ontology in OWL 2 RL with a long chain and a long key draws no warning.
#[test]
fn owl_rl_runs_warn_about_no_chain_or_key_of_any_length() {
    let ds = dataset(
        ":o a owl:Ontology . :p a owl:ObjectProperty . :q a owl:ObjectProperty .
        :r a owl:ObjectProperty . :s a owl:ObjectProperty . :t a owl:ObjectProperty .
        :t owl:propertyChainAxiom ( :p :q :r :s ) .
        :u owl:propertyChainAxiom ( :p :q ) . :u a owl:ObjectProperty .
        :K a owl:Class . :K owl:hasKey ( :p :q :r ) .",
    );
    let w = rl(&ds);
    assert!(w.is_empty(), "{w:?}");
    let clean =
        dataset(":o a owl:Ontology . :A a owl:Class . :B a owl:Class . :A rdfs:subClassOf :B .");
    assert!(rl(&clean).is_empty());
}

/// The gap table is empty: no rule of the subset is limited to a size.
#[test]
fn the_gap_table_is_empty() {
    assert_eq!(rl_gaps(), Vec::<(&str, usize, &str)>::new());
}

/// The JSON operations the bindings call answer as the HTTP routes do.
#[test]
fn json_operations_answer_in_the_route_forms() {
    let (_dir, ds) = on_disk(BASE);
    let call = |op: &str, a: serde_json::Value| wire::call(&ds, op, &a, &opts());
    let s = call("summary", serde_json::json!({})).unwrap();
    assert_eq!(s["axioms"]["SubClassOf"], 1, "{s}");
    assert!(s.get("inferences").is_none());
    let p = call("axioms", serde_json::json!({"type": "SubClassOf"})).unwrap();
    assert_eq!(p["total"], 1);
    assert_eq!(p["axioms"][0]["type"], "SubClassOf");
    assert_eq!(
        sparkles_owl::json::read_axiom(&p["axioms"][0]["axiom"]).unwrap(),
        some_ab()
    );
    assert!(matches!(
        call("axioms", serde_json::json!({"about": ex("nothing")})),
        Err(Error::NotFound(_))
    ));
    let c = call("check", serde_json::json!({"profiles": ["el", "ql"]})).unwrap();
    assert_eq!(c["reports"].as_array().unwrap().len(), 2);
    // axioms as functional-style strings with the dataset's prefixes
    ds.set_prefix("ex", "http://ex.org/").unwrap();
    // the snapshot keeps the state before the edit for the diff
    let (before, _keep) = head(&ds);
    let e = call(
        "edit",
        serde_json::json!({"add": ["SubClassOf(ex:B ex:C)"], "remove": [sparkles_owl::json::axiom(&some_ab())]}),
    )
    .unwrap();
    assert_eq!(e["removed"], 1, "{e}");
    assert_eq!(e["added"], 1, "{e}");
    let At::Commit(from) = before else {
        unreachable!()
    };
    let d = call("diff", serde_json::json!({"from": from})).unwrap();
    assert_eq!(d["addedCount"], 1, "{d}");
    assert_eq!(d["removedCount"], 1, "{d}");
    let r = call("removeEntity", serde_json::json!({"iri": ex("C")})).unwrap();
    assert!(r["removed"].as_u64().unwrap() >= 2, "{r}");
    for (op, a) in [
        ("summary", serde_json::json!({"nope": 1})),
        ("axioms", serde_json::json!({"limit": 0})),
        ("edit", serde_json::json!({})),
        ("edit", serde_json::json!({"add": ["SubClassOf(ex:A"]})),
        ("diff", serde_json::json!({})),
        ("nothing", serde_json::json!({})),
    ] {
        assert!(matches!(call(op, a), Err(Error::Invalid(_))), "{op}");
    }
}

// ---------------------------------------------- roadmap item 540: accessors ------

const ENTITIES: &str = ":o a owl:Ontology .
    :A a owl:Class . :B a owl:Class . :C a owl:Class . :D a owl:Class .
    :p a owl:ObjectProperty . :q a owl:ObjectProperty . :d a owl:DatatypeProperty .
    :A rdfs:subClassOf :B , [ a owl:Restriction ; owl:onProperty :p ; owl:someValuesFrom :C ] .
    :A owl:equivalentClass :D . :B owl:disjointWith :C .
    :A rdfs:label \"A\" , \"Ah\"@fr .
    :p rdfs:domain :A ; rdfs:range :B ; rdfs:subPropertyOf :q ; a owl:TransitiveProperty .
    :p owl:inverseOf :q .
    :d rdfs:domain :A ; rdfs:range xsd:integer ; a owl:FunctionalProperty .
    :a a :A , :B . :a :p :b . :a :d 3 . :c a :A .
    :e a owl:NamedIndividual , [ a owl:Restriction ; owl:onProperty :p ; owl:hasValue :a ] .";

#[test]
fn entity_accessors_answer_from_the_terminology() {
    let ds = dataset(ENTITIES);
    let o = ds.ontology().graph("default").open().unwrap();
    let onto = &o.ontology;
    let names = |cs: Vec<Class>| {
        cs.iter()
            .map(|c| c.as_str().to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(names(onto.classes()), [ex("A"), ex("B"), ex("C"), ex("D")]);
    assert_eq!(onto.object_properties().len(), 2);
    let a = o.class(&ex("A")).unwrap();
    assert_eq!(
        onto.super_classes(&a),
        vec![
            class("B"),
            ClassExpression::some(ObjectProperty::new(ex("p")), class("C"))
        ]
    );
    assert_eq!(onto.sub_classes(class("B")), vec![class("A")]);
    assert_eq!(onto.equivalent_classes(&a), vec![class("D")]);
    assert_eq!(onto.disjoint_classes(class("B")), vec![class("C")]);
    assert_eq!(onto.labels(&ex("A")).len(), 2);
    let p = o.object_property(&ex("p")).unwrap();
    assert_eq!(onto.object_property_domains(&p), vec![class("A")]);
    assert_eq!(onto.object_property_ranges(&p), vec![class("B")]);
    assert_eq!(
        onto.super_object_properties(&p),
        vec![ObjectProperty::new(ex("q")).into()]
    );
    assert_eq!(
        onto.inverse_object_properties(ObjectProperty::new(ex("q"))),
        vec![p.clone().into()]
    );
    assert_eq!(
        onto.object_property_characteristics(&p),
        vec![AxiomType::TransitiveObjectProperty]
    );
    let d = o.data_property(&ex("d")).unwrap();
    assert_eq!(onto.data_property_domains(&d), vec![class("A")]);
    assert!(onto.is_functional_data_property(&d));
    assert_eq!(onto.data_property_ranges(&d).len(), 1);
    // §2.5: an IRI not used as the asked kind is NotFound
    assert!(matches!(o.class(&ex("p")), Err(Error::NotFound(_))));
    assert!(matches!(o.class(&ex("nothing")), Err(Error::NotFound(_))));
    // the class assertion of a class expression is read with the terminology
    assert_eq!(onto.types(&Individual::named(ex("e"))).len(), 1);
}

#[test]
fn instances_types_and_property_assertions_stream_from_the_store() {
    let ds = dataset(ENTITIES);
    let o = ds.ontology().graph("default").open().unwrap();
    // assertions of named classes stay in the store
    assert!(o.ontology.instances(class("A")).is_empty());
    let mut instances = Vec::new();
    o.instances(&Class::new(ex("A")), &opts(), |i, _| {
        instances.push(i);
        Ok(true)
    })
    .unwrap();
    instances.sort();
    assert_eq!(
        instances,
        vec![Individual::named(ex("a")), Individual::named(ex("c"))]
    );
    // a stopped stream stops
    let mut first = 0;
    o.instances(&Class::new(ex("A")), &opts(), |_, _| {
        first += 1;
        Ok(false)
    })
    .unwrap();
    assert_eq!(first, 1);
    let a = Individual::named(ex("a"));
    let mut types = Vec::new();
    o.types_of(&a, &opts(), |c, _| {
        types.push(c);
        Ok(true)
    })
    .unwrap();
    types.sort();
    assert_eq!(types, vec![class("A"), class("B")]);
    let mut asserted = Vec::new();
    o.property_assertions(&a, &opts(), |ax, _| {
        asserted.push(ax.axiom_type());
        Ok(true)
    })
    .unwrap();
    asserted.sort();
    assert_eq!(
        asserted,
        vec![
            AxiomType::ObjectPropertyAssertion,
            AxiomType::DataPropertyAssertion
        ]
    );
    // an individual the store does not hold has none
    let mut none = 0;
    o.types_of(&Individual::named(ex("zz")), &opts(), |_, _| {
        none += 1;
        Ok(true)
    })
    .unwrap();
    assert_eq!(none, 0);
}

#[test]
fn entities_used_only_by_stored_assertions_are_found() {
    let ds = dataset(
        ":o a owl:Ontology . :alice a :Person ; :knows :bob ; :age 3 ; rdfs:seeAlso :x .
         :carol owl:sameAs :dave . :erin owl:differentFrom :carol .",
    );
    let o = ds
        .ontology()
        .graph("default")
        .mode(Mode::Lenient)
        .open()
        .unwrap();
    let kinds = |iri: &str| o.kinds(&ex(iri), &opts()).unwrap();
    assert!(o.class(&ex("Person")).is_ok());
    assert_eq!(kinds("Person"), vec![EntityKind::Class]);
    assert_eq!(kinds("knows"), vec![EntityKind::ObjectProperty]);
    assert_eq!(kinds("age"), vec![EntityKind::DataProperty]);
    for i in ["alice", "carol", "dave", "erin"] {
        assert!(o.named_individual(&ex(i)).is_ok(), "{i}");
    }
    assert!(o.class(&ex("alice")).is_err());
    assert!(o.object_property(&ex("age")).is_err());
    assert!(matches!(
        o.entity(EntityKind::Class, &ex("nothing"), &opts()),
        Err(Error::NotFound(_))
    ));
    // the equalities of an individual stream in both directions
    let mut seen = Vec::new();
    o.equalities(&Individual::named(ex("carol")), &opts(), |ax, _| {
        seen.push(ax.axiom_type());
        Ok(true)
    })
    .unwrap();
    seen.sort();
    assert_eq!(
        seen,
        vec![AxiomType::SameIndividual, AxiomType::DifferentIndividuals]
    );
    let body = wire::call(
        &ds,
        "entity",
        &serde_json::json!({"iri": ex("carol"), "assertions": true, "mode": "lenient"}),
        &opts(),
    )
    .unwrap();
    let carol = &body["namedIndividual"];
    assert_eq!(
        carol["sameIndividuals"].as_array().unwrap().len(),
        1,
        "{body}"
    );
    assert_eq!(carol["differentIndividuals"].as_array().unwrap().len(), 1);
}

#[test]
fn equalities_stream_once_and_fill_each_list_on_its_own() {
    let ds = dataset(
        ":o a owl:Ontology . :a owl:sameAs :b , :c . :b owl:sameAs :a .
         :a owl:differentFrom :d .",
    );
    let o = ds
        .ontology()
        .graph("default")
        .mode(Mode::Lenient)
        .open()
        .unwrap();
    let mut n = 0;
    o.equalities(&Individual::named(ex("a")), &opts(), |_, _| {
        n += 1;
        Ok(true)
    })
    .unwrap();
    // a sameAs b and its reverse are one axiom in one graph
    assert_eq!(n, 3);
    let body = wire::call(
        &ds,
        "entity",
        &serde_json::json!({"iri": ex("a"), "assertions": true, "mode": "lenient", "limit": 1}),
        &opts(),
    )
    .unwrap();
    let a = &body["namedIndividual"];
    assert_eq!(a["sameIndividuals"].as_array().unwrap().len(), 1, "{body}");
    assert_eq!(
        a["differentIndividuals"].as_array().unwrap().len(),
        1,
        "{body}"
    );
    assert_eq!(body["truncated"], true);
}

#[test]
fn streamed_different_from_self_appears_in_equalities_and_entity_wire() {
    let ds = dataset(":o a owl:Ontology . :a a owl:NamedIndividual ; owl:differentFrom :a .");
    let o = ds
        .ontology()
        .graph("default")
        .mode(Mode::Strict)
        .open()
        .unwrap();
    let mut seen = Vec::new();
    o.equalities(&Individual::named(ex("a")), &opts(), |ax, _| {
        seen.push(ax.kind);
        Ok(true)
    })
    .unwrap();
    assert_eq!(
        seen,
        vec![AxiomKind::DifferentIndividuals(
            [Individual::named(ex("a")), Individual::named(ex("a"))].into()
        )]
    );

    let body = wire::call(
        &ds,
        "entity",
        &serde_json::json!({"iri": ex("a"), "assertions": true, "mode": "strict"}),
        &opts(),
    )
    .unwrap();
    let diff = body["namedIndividual"]["differentIndividuals"]
        .as_array()
        .unwrap();
    assert_eq!(diff.len(), 1, "assertions=true {body}");
    assert_eq!(diff[0]["expression"], ex("a"), "assertions=true {body}");

    // With assertions=false, bare owl:differentFrom triples stay out of the eager read,
    // while an AllDifferent blank-node axiom is held in `o.ontology` and exercises the
    // eager `onto.different_individuals(&i)` wire path.
    let body_no_assert = wire::call(
        &ds,
        "entity",
        &serde_json::json!({"iri": ex("a"), "assertions": false, "mode": "strict"}),
        &opts(),
    )
    .unwrap();
    assert!(
        body_no_assert["namedIndividual"]["differentIndividuals"]
            .as_array()
            .unwrap()
            .is_empty(),
        "bare triple should not appear with assertions=false: {body_no_assert}"
    );

    let ds_all_diff = dataset(
        ":o a owl:Ontology . :a a owl:NamedIndividual . \
         [] a owl:AllDifferent ; owl:members ( :a :a ) .",
    );
    let body_eager = wire::call(
        &ds_all_diff,
        "entity",
        &serde_json::json!({"iri": ex("a"), "assertions": false, "mode": "strict"}),
        &opts(),
    )
    .unwrap();
    let diff_eager = body_eager["namedIndividual"]["differentIndividuals"]
        .as_array()
        .unwrap();
    assert_eq!(diff_eager.len(), 1, "eager assertions=false {body_eager}");
    assert_eq!(
        diff_eager[0]["expression"],
        ex("a"),
        "eager assertions=false {body_eager}"
    );
}

#[test]
fn streams_give_every_graph_of_an_assertion() {
    let held = ":o a owl:Ontology . :A a owl:Class . :p a owl:ObjectProperty .
        :a a owl:NamedIndividual , [ a owl:Restriction ; owl:onProperty :p ; owl:someValuesFrom :A ] .
        [] a owl:NegativePropertyAssertion ; owl:sourceIndividual :a ;
           owl:assertionProperty :p ; owl:targetIndividual :a .";
    let ds = dataset(&format!("GRAPH :g1 {{ {held} }} GRAPH :g2 {{ {held} }}"));
    let o = ds.ontology().graphs([ex("g1"), ex("g2")]).open().unwrap();
    let a = Individual::named(ex("a"));
    let mut graphs = Vec::new();
    o.types_of(&a, &opts(), |_, g| {
        graphs.push(g);
        Ok(true)
    })
    .unwrap();
    graphs.sort();
    assert_eq!(graphs, vec![0, 1]);
    let mut graphs = Vec::new();
    o.property_assertions(&a, &opts(), |_, g| {
        graphs.push(g);
        Ok(true)
    })
    .unwrap();
    graphs.sort();
    assert_eq!(graphs, vec![0, 1]);
}

#[test]
fn streams_read_only_the_graphs_of_the_ontology() {
    let ds = dataset(&format!(
        "GRAPH :g {{ {ENTITIES} }} GRAPH :other {{ :x a :A . }}"
    ));
    let o = ds.ontology().graph(&ex("g")).open().unwrap();
    let mut instances = Vec::new();
    o.instances(&Class::new(ex("A")), &opts(), |i, g| {
        assert_eq!(o.graph_name(g), ex("g"));
        instances.push(i);
        Ok(true)
    })
    .unwrap();
    assert_eq!(instances.len(), 2, "{instances:?}");
}

#[test]
fn the_scope_builds_reads_checks_and_edits() {
    let ds = dataset(BASE);
    let scope = ds.ontology().graph("default").imports(false);
    assert_eq!(scope.request().imports, ImportMode::None);
    let reports = scope.check(&[Profile::El]).unwrap();
    assert_eq!(reports.len(), 1);
    let done = scope
        .edit(|e| {
            e.remove(&some_ab())?
                .add(Axiom::sub_class_of(class("B"), class("C")))?
                .message("builder");
            Ok(())
        })
        .unwrap();
    assert_eq!(done.removed, 1);
    assert_eq!(done.added, 1);
    let o = scope.open().unwrap();
    assert_eq!(o.ontology.super_classes(class("B")), vec![class("C")]);
    // an axiom the forward mapping cannot write is refused before anything is written
    let head = ds.head_commit().seq;
    let bad = scope.edit(|e| {
        e.add(Axiom::disjoint_classes([class("A")]))?;
        Ok(())
    });
    assert!(matches!(bad, Err(Error::Invalid(_))), "{:?}", bad.err());
    assert_eq!(ds.head_commit().seq, head);
    // an invalid graph IRI is reported by the call that ends the scope
    assert!(matches!(
        ds.ontology().graph("not an iri").open(),
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        ds.ontology()
            .graph("default")
            .at(At::Commit(1))
            .edit(|_| Ok(())),
        Err(Error::Invalid(_))
    ));
}

#[test]
fn entity_operations_answer_in_the_route_forms() {
    let ds = dataset(ENTITIES);
    let call = |op: &str, a: serde_json::Value| wire::call(&ds, op, &a, &opts());
    let page = call(
        "entities",
        serde_json::json!({"kind": "Class,ObjectProperty", "limit": 3}),
    )
    .unwrap();
    assert_eq!(page["total"], 6, "{page}");
    assert_eq!(page["entities"].as_array().unwrap().len(), 3);
    assert_eq!(page["next"], 3);
    let a = call("entity", serde_json::json!({"iri": ex("A")})).unwrap();
    assert_eq!(a["kinds"], serde_json::json!(["Class"]));
    assert_eq!(
        a["class"]["superClasses"].as_array().unwrap().len(),
        2,
        "{a}"
    );
    assert_eq!(a["class"]["instances"], serde_json::json!([]));
    assert_eq!(a["labels"].as_array().unwrap().len(), 2);
    let streamed = call(
        "entity",
        serde_json::json!({"iri": ex("A"), "assertions": true, "limit": 1}),
    )
    .unwrap();
    assert_eq!(streamed["class"]["instances"].as_array().unwrap().len(), 1);
    assert_eq!(streamed["truncated"], true);
    let p = call(
        "entity",
        serde_json::json!({"iri": ex("p"), "kind": "ObjectProperty"}),
    )
    .unwrap();
    assert_eq!(
        p["objectProperty"]["characteristics"],
        serde_json::json!(["TransitiveObjectProperty"])
    );
    assert_eq!(p["objectProperty"]["domains"][0]["expression"], ex("A"));
    let i = call(
        "entity",
        serde_json::json!({"iri": ex("e"), "assertions": true}),
    )
    .unwrap();
    assert_eq!(
        i["namedIndividual"]["types"][0]["expression"]["type"], "ObjectHasValue",
        "{i}"
    );
    for (a, not_found) in [
        (serde_json::json!({"iri": ex("nothing")}), true),
        (serde_json::json!({"iri": ex("p"), "kind": "Class"}), true),
        (serde_json::json!({"iri": ex("A"), "kind": "Thing"}), false),
        (serde_json::json!({}), false),
    ] {
        let r = call("entity", a.clone());
        if not_found {
            assert!(matches!(r, Err(Error::NotFound(_))), "{a}");
        } else {
            assert!(matches!(r, Err(Error::Invalid(_))), "{a}");
        }
    }
    assert!(matches!(
        call("entities", serde_json::json!({"kind": "Thing"})),
        Err(Error::Invalid(_))
    ));
}

#[test]
fn direct_open_at_uses_the_datasets_query_pool() {
    use crate::DatasetOptions;
    use crate::sparql::pool::QueryPool;
    use crate::store::Store;

    let pool = QueryPool::new(8 << 20);
    let ds = Dataset::from_store_with(
        Store::in_memory(Default::default()),
        DatasetOptions {
            pool: Some(pool.clone()),
            ..Default::default()
        },
    );
    ds.update(&format!("{PREFIXES} INSERT DATA {{ {BASE} }}"))
        .unwrap();
    let snap = ds.store().snapshot();
    let req = OntologyRequest::default();
    let baseline = pool.granted();
    let held = pool
        .try_grant((8 << 20) - pool.granted())
        .expect("fill the pool");
    let opts = QueryOptions {
        no_cache: true,
        ..Default::default()
    };
    match ds.ontology().open_at(&snap, &req, &opts) {
        Err(Error::BudgetExceeded(b)) => {
            assert_eq!(b.kind, crate::BudgetKind::ServerMemory);
        }
        Err(e) => panic!("expected a pool refusal, got {e:?}"),
        Ok(_) => panic!("expected a pool refusal, got Ok"),
    }
    drop(held);
    let opened = ds
        .ontology()
        .open_at(&snap, &req, &opts)
        .expect("open succeeds once the pool has room");
    assert!(pool.granted() > baseline);
    drop(opened);
}

// OWL 2 EL classification (spec F24)

mod classification {
    use super::*;
    use crate::handles::ontology::classify::{Classified, ClassifyRequest};
    use crate::handles::ontology::wire;
    use serde_json::json;
    use std::collections::BTreeSet;

    const ONTO: &str = ":partOf a owl:ObjectProperty .
        :Nucleus rdfs:subClassOf [ a owl:Restriction ; owl:onProperty :partOf ;
                                   owl:someValuesFrom :Cell ] .
        :CellPart owl:equivalentClass [ a owl:Restriction ; owl:onProperty :partOf ;
                                        owl:someValuesFrom :Cell ] .
        :Nucleus rdfs:subClassOf :Organelle .
        :Cell a owl:Class . :Organelle a owl:Class .";

    fn c(local: &str) -> Class {
        Class::new(ex(local))
    }

    fn named(g: &str) -> GraphRef {
        GraphRef::Named(g.to_string())
    }

    const DL663_CHAIN: &str = "
        :o a owl:Ontology .
        :A a owl:Class . :B a owl:Class . :C a owl:Class . :D a owl:Class .
        :r a owl:ObjectProperty . :t a owl:ObjectProperty .
        :t owl:propertyChainAxiom ( :r owl:topObjectProperty ) .
        :A rdfs:subClassOf [ a owl:Restriction ; owl:onProperty :r ; owl:someValuesFrom :B ] .
    ";
    const DL663_DOMAIN: &str = ":t rdfs:domain :D .";

    fn dl663_has_domain(answer: &Classified) -> bool {
        answer.classification.taxonomy.is_subclass(&c("A"), &c("D"))
    }

    fn dl663_partial_chain(answer: &Classified) {
        use sparkles_owl::classify::{Excluded, Gap};

        let chain = sparkles_owl::ofn_read::parse_axiom(
            "SubObjectPropertyOf(ObjectPropertyChain(<http://ex.org/r> owl:topObjectProperty) <http://ex.org/t>)",
            &[],
        )
        .unwrap();
        assert_eq!(
            answer.excluded.as_slice(),
            [Excluded {
                axiom: chain.kind,
                gap: Gap::Partial("property chains through the top object property"),
            }],
        );
        assert!(answer.classification.complete_for_taken);
        assert!(!answer.classification.complete);
        assert_eq!(answer.classification.stats.unmapped, 0);
        assert!(!answer.classification.taxonomy.is_subclass(&c("C"), &c("D")));
    }

    #[test]
    fn dl663_dataset_default_answer_is_cached() {
        let ds = dataset(&format!("{DL663_CHAIN} {DL663_DOMAIN}"));
        let h = ds.ontology();
        let req = OntologyRequest::default();
        let cr = ClassifyRequest::default();
        let first = h.classify(&req, &cr, &opts()).unwrap();
        assert!(!first.reused);
        dl663_partial_chain(&first);
        let cached = h.classify(&req, &cr, &opts()).unwrap();
        assert!(cached.reused);
        assert!(Arc::ptr_eq(&first.classification, &cached.classification));
        assert_eq!(first.publication.id, cached.publication.id);
        assert!(
            dl663_has_domain(&first) && dl663_has_domain(&cached),
            "dl663 missing: Dataset default cached domain",
        );
        println!("dl663 ok: Dataset default cached domain");
    }

    #[test]
    fn dl663_dataset_el_only_keeps_its_partition() {
        let ds = dataset(&format!("{DL663_CHAIN} {DL663_DOMAIN}"));
        let h = ds.ontology();
        let req = OntologyRequest::default();
        let default = ClassifyRequest::default();
        let el_only = ClassifyRequest {
            el_only: true,
            ..Default::default()
        };
        let first = h.classify(&req, &default, &opts()).unwrap();
        let elk = h.classify(&req, &el_only, &opts()).unwrap();
        dl663_partial_chain(&elk);
        assert!(!dl663_has_domain(&elk));
        assert!(!elk.reused && elk.retained);
        let again = h.classify(&req, &el_only, &opts()).unwrap();
        assert!(again.reused && again.retained);
        assert!(Arc::ptr_eq(&elk.classification, &again.classification));
        assert_eq!(again.publication.id, elk.publication.id);
        assert_eq!(again.classification.taxonomy, elk.classification.taxonomy);
        let cached = h.classify(&req, &default, &opts()).unwrap();
        assert!(cached.reused && cached.retained);
        assert!(Arc::ptr_eq(&first.classification, &cached.classification));
        assert_eq!(cached.publication.id, first.publication.id);

        let default_source = cached.publication.identity();
        let elk_source = elk.publication.identity();
        assert_eq!(default_source["commit"], elk_source["commit"]);
        assert_eq!(default_source["producer"]["elOnly"], false);
        assert_eq!(elk_source["producer"]["elOnly"], true);
        assert_ne!(
            default_source["inputFingerprint"],
            elk_source["inputFingerprint"]
        );
        println!("dl663 ok: Dataset EL-only cache partition");
    }

    #[test]
    fn dl663_dataset_domain_edit_refreshes_the_answer() {
        let ds = dataset(DL663_CHAIN);
        let h = ds.ontology();
        let req = OntologyRequest::default();
        let cr = ClassifyRequest::default();
        let classify = || h.classify(&req, &cr, &opts()).unwrap();

        let before = classify();
        dl663_partial_chain(&before);
        assert!(!dl663_has_domain(&before));
        assert!(classify().reused);

        ds.update(&format!("{PREFIXES} INSERT DATA {{ {DL663_DOMAIN} }}"))
            .unwrap();
        let added = classify();
        assert!(!added.reused);
        dl663_partial_chain(&added);
        assert_ne!(added.publication.id, before.publication.id);
        assert!(added.opened.snapshot.commit > before.opened.snapshot.commit);
        let fresh = dataset(&format!("{DL663_CHAIN} {DL663_DOMAIN}"))
            .ontology()
            .classify(&req, &cr, &opts())
            .unwrap();
        assert_eq!(added.classification.taxonomy, fresh.classification.taxonomy);
        assert_eq!(added.excluded, fresh.excluded);
        let cached = classify();
        assert!(cached.reused);
        assert!(Arc::ptr_eq(&added.classification, &cached.classification));

        ds.update(&format!("{PREFIXES} DELETE DATA {{ {DL663_DOMAIN} }}"))
            .unwrap();
        let removed = classify();
        assert!(!removed.reused && !dl663_has_domain(&removed));
        dl663_partial_chain(&removed);
        assert_ne!(removed.publication.id, added.publication.id);
        assert_eq!(
            removed.classification.taxonomy,
            before.classification.taxonomy
        );
        assert!(
            dl663_has_domain(&added) && dl663_has_domain(&cached),
            "dl663 missing: Dataset post-edit domain",
        );
        println!("dl663 ok: Dataset post-edit domain");
    }

    #[test]
    fn classifies_and_keeps_the_classification_between_commits() {
        let ds = dataset(ONTO);
        let h = ds.ontology();
        let req = OntologyRequest::default();
        let cr = ClassifyRequest::default();
        let a = h.classify(&req, &cr, &opts()).unwrap();
        let t = &a.classification.taxonomy;
        assert!(a.classification.consistent);
        assert!(a.complete());
        assert!(!a.reused);
        assert!(t.is_subclass(&c("Nucleus"), &c("CellPart")));
        // the same state answers from the kept classification
        let b = h.classify(&req, &cr, &opts()).unwrap();
        assert!(b.reused);
        assert!(Arc::ptr_eq(&a.classification, &b.classification));
        // a commit gives the kept classifier the changed axioms
        ds.update(&format!(
            "{PREFIXES} INSERT DATA {{ :CellPart rdfs:subClassOf :Part . :Cell a owl:Class . }}"
        ))
        .unwrap();
        let d = h.classify(&req, &cr, &opts()).unwrap();
        assert!(!d.reused);
        assert!(d.classification.stats.incremental);
        assert!(
            d.classification
                .taxonomy
                .is_subclass(&c("Nucleus"), &c("Part"))
        );
        // a restricted view never shares the kept classification
        let mut view = opts();
        view.graphs = Some(only(&["default"]));
        let e = h.classify(&req, &cr, &view).unwrap();
        assert!(!e.reused);
        assert!(!e.classification.stats.incremental);
        assert_eq!(e.classification.taxonomy, d.classification.taxonomy);
    }

    #[test]
    fn a_run_stopped_before_it_starts_keeps_the_classification_it_had() {
        let ds = dataset(ONTO);
        let h = ds.ontology();
        let req = OntologyRequest::default();
        let cr = ClassifyRequest::default();
        let a = h.classify(&req, &cr, &opts()).unwrap();
        assert!(
            a.classification
                .taxonomy
                .is_subclass(&c("Nucleus"), &c("Organelle"))
        );
        ds.update(&format!(
            "{PREFIXES} DELETE DATA {{ :Nucleus rdfs:subClassOf :Organelle . }}"
        ))
        .unwrap();
        // a run whose wait for threads ends at the deadline gives the saturation nothing
        crate::handles::ontology::classify::REFUSE_ADMISSION.with(|r| r.set(true));
        assert!(matches!(
            h.classify(&req, &cr, &opts()),
            Err(Error::Timeout)
        ));
        let b = h.classify(&req, &cr, &opts()).unwrap();
        assert!(!b.reused);
        assert!(
            !b.classification
                .taxonomy
                .is_subclass(&c("Nucleus"), &c("Organelle"))
        );
        assert!(
            b.classification
                .taxonomy
                .is_subclass(&c("Nucleus"), &c("CellPart"))
        );
    }

    #[test]
    fn refuses_inferences_and_a_target_it_reads() {
        let ds = dataset(ONTO);
        let h = ds.ontology();
        let req = OntologyRequest {
            inferences: true,
            ..Default::default()
        };
        assert!(matches!(
            h.classify(&req, &ClassifyRequest::default(), &opts()),
            Err(Error::Invalid(_))
        ));
        let read = OntologyRequest {
            graphs: vec![named("http://ex.org/onto")],
            ..Default::default()
        };
        let into_read = ClassifyRequest {
            target: Some(named("http://ex.org/onto")),
            ..Default::default()
        };
        assert!(matches!(
            h.classify(&read, &into_read, &opts()),
            Err(Error::Invalid(_))
        ));
        let into_default = ClassifyRequest {
            target: Some(GraphRef::Default),
            ..Default::default()
        };
        assert!(matches!(
            h.classify(&read, &into_default, &opts()),
            Err(Error::Invalid(_))
        ));
    }

    #[test]
    fn writes_the_taxonomy_with_provenance_and_replaces_it() {
        let ds = dataset(ONTO);
        let h = ds.ontology();
        let req = OntologyRequest::default();
        let target = "http://ex.org/inferred";
        let cr = ClassifyRequest {
            target: Some(named(target)),
            message: Some("classify".into()),
            ..Default::default()
        };
        let a = h.classify(&req, &cr, &opts()).unwrap();
        let w = a.written.as_ref().unwrap();
        assert!(w.receipt.committed);
        let tq = OntologyRequest {
            graphs: vec![named(target)],
            imports: ImportMode::None,
            ..Default::default()
        };
        let o = h.open(&tq, &opts()).unwrap();
        let sub = Axiom::sub_class_of(c("Nucleus"), c("CellPart"));
        assert!(o.ontology.contains(&sub));
        assert_eq!(
            o.ontology.header.iri.as_ref().map(|i| i.as_str()),
            Some(target)
        );
        let prov = |p: &str| {
            o.ontology
                .header
                .annotations
                .iter()
                .filter(|a| a.property.as_str() == format!("http://www.w3.org/ns/prov#{p}"))
                .count()
        };
        assert_eq!(prov("wasGeneratedBy"), 1);
        assert_eq!(prov("generatedAtTime"), 1);
        // a change and a second write remove what is no longer entailed
        ds.update(&format!(
            "{PREFIXES} DELETE DATA {{ :Nucleus rdfs:subClassOf :Organelle . }}"
        ))
        .unwrap();
        h.classify(&req, &cr, &opts()).unwrap();
        let o = h.open(&tq, &opts()).unwrap();
        assert!(
            !o.ontology
                .contains(&Axiom::sub_class_of(c("Nucleus"), c("Organelle")))
        );
        assert!(o.ontology.contains(&sub));
        assert_eq!(
            o.ontology
                .header
                .annotations
                .iter()
                .filter(|a| a.property.as_str().ends_with("wasGeneratedBy"))
                .count(),
            1
        );
        // the read graphs are unchanged
        let src = h.open(&req, &opts()).unwrap();
        assert!(!src.ontology.contains(&sub));
    }

    #[test]
    fn a_write_keeps_the_target_header_and_its_comments() {
        let ds = dataset(&format!(
            "{ONTO} GRAPH <http://ex.org/tax> {{ <http://ex.org/taxonomy> a owl:Ontology ; rdfs:comment \"mine\" . }}"
        ));
        let h = ds.ontology();
        let req = OntologyRequest::default();
        let tq = OntologyRequest {
            graphs: vec![named("http://ex.org/tax")],
            imports: ImportMode::None,
            ..Default::default()
        };
        let before = total(&ds);
        // a class the taxonomy lacks refuses the request before anything is written
        let missing = ClassifyRequest {
            target: Some(named("http://ex.org/tax")),
            about: Some("http://ex.org/Nobody".into()),
            ..Default::default()
        };
        assert!(matches!(
            h.classify(&req, &missing, &opts()),
            Err(Error::NotFound(_))
        ));
        assert_eq!(total(&ds), before);
        let cr = ClassifyRequest {
            target: Some(named("http://ex.org/tax")),
            ..Default::default()
        };
        for _ in 0..2 {
            h.classify(&req, &cr, &opts()).unwrap();
            let o = h.open(&tq, &opts()).unwrap();
            let header = &o.ontology.header;
            assert_eq!(
                header.iri.as_ref().map(|i| i.as_str()),
                Some("http://ex.org/taxonomy")
            );
            assert!(
                o.ontology.other_headers.is_empty(),
                "{:?}",
                o.ontology.other_headers
            );
            let values = |p: &str| -> Vec<String> {
                header
                    .annotations
                    .iter()
                    .filter(|a| a.property.as_str() == p)
                    .map(|a| format!("{:?}", a.value))
                    .collect()
            };
            assert_eq!(values("http://www.w3.org/ns/prov#wasGeneratedBy").len(), 1);
            let comments = values(sparkles_owl::vocab::RDFS_COMMENT);
            assert_eq!(comments.len(), 2, "{comments:?}");
            assert!(comments.iter().any(|c| c.contains("mine")), "{comments:?}");
        }
    }

    #[test]
    fn budgets_bound_a_run() {
        let ds = dataset(ONTO);
        let h = ds.ontology();
        let mut tight = opts();
        tight.max_memory_bytes = Some(100);
        let e = h
            .classify(
                &OntologyRequest::default(),
                &ClassifyRequest::default(),
                &tight,
            )
            .err()
            .unwrap();
        assert!(
            matches!(&e, Error::BudgetExceeded(b) if b.kind == crate::BudgetKind::Memory),
            "{e:?}"
        );
        // the kept classifier starts again after the failure
        let ok = h
            .classify(
                &OntologyRequest::default(),
                &ClassifyRequest::default(),
                &opts(),
            )
            .unwrap();
        assert!(
            ok.classification
                .taxonomy
                .is_subclass(&c("Nucleus"), &c("CellPart"))
        );
        let mut late = opts();
        late.deadline = Some(Instant::now());
        // a kept classification answers without work, so a past deadline does not stop it
        let kept = h
            .classify(
                &OntologyRequest::default(),
                &ClassifyRequest::default(),
                &late,
            )
            .unwrap();
        assert!(kept.reused);
        let fresh = dataset(ONTO);
        let r = fresh.ontology().classify(
            &OntologyRequest::default(),
            &ClassifyRequest::default(),
            &late,
        );
        assert!(matches!(r, Err(Error::Timeout)), "{:?}", r.err());
    }

    fn terminology() -> ClassifyRequest {
        ClassifyRequest {
            assertions: false,
            ..Default::default()
        }
    }

    /// The default classifies the whole ontology, the terminology with the assertions the
    /// store holds (item 1279). A store with an assertion that has logical content
    /// answers with it and keeps that run in its own assertion-inclusive slot (item 590),
    /// while `assertions: false` reads the terminology alone in its separate slot and
    /// counts the assertion as left out.
    #[test]
    fn the_default_classifies_with_the_assertions() {
        use sparkles_owl::classify::{Consistency, Gap, NOT_READ};
        assert!(ClassifyRequest::default().assertions);
        let ds = dataset(&format!(
            "{ONTO} :Cell owl:disjointWith :Organelle . :x a :Cell , :Organelle ."
        ));
        let h = ds.ontology();
        let req = OntologyRequest::default();
        let all = h
            .classify(&req, &ClassifyRequest::default(), &opts())
            .unwrap();
        assert_eq!(all.classification.consistency, Consistency::Inconsistent);
        assert!(all.excluded.is_empty(), "{:?}", all.excluded);
        assert!(all.retained && !all.reused);
        assert!(all.publication.metadata().assertions);
        let tbox = h.classify(&req, &terminology(), &opts()).unwrap();
        assert!(tbox.classification.consistent);
        assert!(tbox.retained && !tbox.reused);
        assert_ne!(tbox.publication.id, all.publication.id);
        assert!(matches!(
            &tbox.excluded[..],
            [e] if matches!(&e.gap, Gap::Outside { rule, .. } if rule == NOT_READ)
        ));
        // the default assertions slot is kept separately from the terminology slot and
        // reuses its own kept publication
        let again = h
            .classify(&req, &ClassifyRequest::default(), &opts())
            .unwrap();
        assert_eq!(again.classification.consistency, Consistency::Inconsistent);
        assert!(again.retained && again.reused);
        assert_eq!(again.publication.id, all.publication.id);
    }

    /// Both the default assertion-inclusive slot and the terminology-only slot are kept
    /// independently, including across commits that add assertions with logical content.
    #[test]
    fn a_default_run_whose_assertions_add_nothing_is_kept() {
        let ds = dataset(&format!(
            "{ONTO} :Cell rdfs:label \"cell\" . :doc rdfs:comment \"a note\" ."
        ));
        let h = ds.ontology();
        let req = OntologyRequest::default();
        let first = h
            .classify(&req, &ClassifyRequest::default(), &opts())
            .unwrap();
        assert!(first.classification.complete, "{:?}", first.excluded);
        assert!(first.retained && !first.reused);
        assert!(first.publication.metadata().assertions);
        let tbox = h.classify(&req, &terminology(), &opts()).unwrap();
        assert!(!tbox.reused && tbox.retained);
        assert!(!tbox.publication.metadata().assertions);
        assert_ne!(tbox.publication.id, first.publication.id);
        let again = h
            .classify(&req, &ClassifyRequest::default(), &opts())
            .unwrap();
        assert!(again.reused && again.retained);
        assert_eq!(again.publication.id, first.publication.id);
        ds.update(&format!("{PREFIXES} INSERT DATA {{ :x a :Nucleus }}"))
            .unwrap();
        let after = h
            .classify(&req, &ClassifyRequest::default(), &opts())
            .unwrap();
        assert!(after.classification.complete, "{:?}", after.excluded);
        assert!(after.retained && !after.reused);
        assert!(after.publication.metadata().assertions);
        // the kept run of the terminology at this commit keeps its own slot
        let tbox = h.classify(&req, &terminology(), &opts()).unwrap();
        assert!(!tbox.classification.complete && tbox.retained);
        let last = h
            .classify(&req, &ClassifyRequest::default(), &opts())
            .unwrap();
        assert!(last.classification.complete && last.retained && last.reused);
        assert_eq!(last.publication.id, after.publication.id);
        assert!(last.publication.metadata().assertions);
        assert_eq!(last.publication.id, after.publication.id);
    }

    /// A default run that writes its taxonomy refuses a commit between the
    /// classification and the write, as a run with the assertions does, even when the
    /// kept run of the terminology answered it, since that commit can add an assertion
    /// with logical content. A run of the terminology alone writes across a commit that
    /// leaves the terminology as it was.
    #[test]
    fn a_default_write_refuses_a_commit_after_the_classification() {
        let ds = dataset(ONTO);
        let h = ds.ontology();
        let req = OntologyRequest::default();
        for (assertions, individual) in [(true, "x"), (false, "y")] {
            let racing = ds.clone();
            // each case inserts its own individual, so that each race makes a commit
            let raced = std::rc::Rc::new(std::cell::Cell::new(false));
            let made = raced.clone();
            super::super::classify::BEFORE_TAXONOMY_WRITE.with(|hook| {
                *hook.borrow_mut() = Some(Box::new(move || {
                    let stats = racing
                        .update(&format!(
                            "{PREFIXES} INSERT DATA {{ :{individual} a :Nucleus }}"
                        ))
                        .unwrap();
                    made.set(stats.inserted == 1 && stats.commit.is_some_and(|r| r.committed));
                }));
            });
            let write = ClassifyRequest {
                assertions,
                target: Some(named("http://ex.org/taxonomy")),
                ..Default::default()
            };
            let out = h.classify(&req, &write, &opts());
            if assertions {
                assert!(
                    matches!(&out, Err(Error::Conflict(m)) if m.contains("with its assertions")),
                    "{:?}",
                    out.err()
                );
            } else {
                assert!(out.unwrap().written.unwrap().receipt.committed);
            }
            assert!(
                raced.get(),
                "assertions {assertions}: the race made no commit"
            );
        }
    }

    /// A SWRL rule in RDF, `A(?x) -> B(?x)`, with `A(i)` and `A` disjoint from `B`, which
    /// make the ontology inconsistent. Its atom lists carry the `swrl:AtomList` type, as
    /// OML's adapter and Protégé write them. A lenient read maps the rule and its atoms to
    /// assertions about anonymous individuals.
    const SWRL_RULE: &str = "
        :A a owl:Class . :B a owl:Class . :A owl:disjointWith :B . :i a :A .
        :x a swrl:Variable .
        [] a swrl:Imp ;
           swrl:body [ a swrl:AtomList ; rdf:rest rdf:nil ;
                       rdf:first [ a swrl:ClassAtom ; swrl:classPredicate :A ; swrl:argument1 :x ] ] ;
           swrl:head [ a swrl:AtomList ; rdf:rest rdf:nil ;
                       rdf:first [ a swrl:ClassAtom ; swrl:classPredicate :B ; swrl:argument1 :x ] ] .";

    /// The classification cannot run a SWRL rule, so a rule's triples map to no axiom
    /// instead of reading as assertions (item 1302). Every classification of the store
    /// and of the file then answers incomplete with the rule's own triples unmapped, a run
    /// with the assertions as much as one of the terminology alone and one that the kept
    /// run of the terminology answers, and a strict run refuses. The atom lists of a rule
    /// already mapped to no axiom, so a rule without them, here a `swrl:Imp` and a
    /// `swrl:Variable` typing alone, is the one that answered complete when its triples
    /// read as assertions.
    #[test]
    fn a_swrl_rule_leaves_every_classification_incomplete() {
        use sparkles_owl::classify::Consistency;
        let incomplete = |k: &sparkles_owl::classify::Classification, what: &str| {
            assert!(!k.complete, "{what}");
            assert!(k.stats.unmapped > 0, "{what}: {:?}", k.unmapped);
            assert!(
                k.unmapped
                    .triples
                    .iter()
                    .any(super::super::classify::rule_triple),
                "{what}: {:?}",
                k.unmapped
            );
            assert_ne!(k.consistency, Consistency::Consistent, "{what}");
        };
        let strict = ClassifyRequest {
            strict: true,
            ..Default::default()
        };
        let ds = Dataset::memory();
        ds.update(&format!(
            "{PREFIXES} PREFIX swrl: <http://www.w3.org/2003/11/swrl#> INSERT DATA {{ {SWRL_RULE} }}"
        ))
        .unwrap();
        let h = ds.ontology();
        let req = OntologyRequest::default();
        for (what, c) in [
            ("default", ClassifyRequest::default()),
            ("terminology", terminology()),
            ("default after the kept run", ClassifyRequest::default()),
        ] {
            let out = h.classify(&req, &c, &opts()).unwrap();
            incomplete(&out.classification, what);
        }
        let Err(err) = h.classify(&req, &strict, &opts()) else {
            panic!("a strict classification of the store answered");
        };
        assert!(err.to_string().contains("map to no axiom"), "{err}");
        // a rule without atom lists, whose every triple is in the SWRL namespace
        let bare = Dataset::memory();
        bare.update(&format!(
            "{PREFIXES} PREFIX swrl: <http://www.w3.org/2003/11/swrl#> INSERT DATA {{
                :A a owl:Class . :i a :A . :x a swrl:Variable . [] a swrl:Imp . }}"
        ))
        .unwrap();
        let out = bare
            .ontology()
            .classify(&req, &ClassifyRequest::default(), &opts())
            .unwrap();
        incomplete(&out.classification, "a rule without atom lists");

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rule.ttl");
        std::fs::write(
            &path,
            format!(
                "@prefix : <http://ex.org/> .
                 @prefix owl: <http://www.w3.org/2002/07/owl#> .
                 @prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .
                 @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
                 @prefix swrl: <http://www.w3.org/2003/11/swrl#> .
                 {SWRL_RULE}\n"
            ),
        )
        .unwrap();
        let file = super::file::OntologyFile::read(&path, &req, 1)
            .unwrap()
            .expect("turtle file reads directly");
        for (what, c) in [
            ("file default", ClassifyRequest::default()),
            ("file terminology", terminology()),
        ] {
            let out = file.classify(&c, &opts()).unwrap();
            incomplete(&out.classification, what);
        }
        let Err(err) = file.classify(&strict, &opts()) else {
            panic!("a strict classification of the file answered");
        };
        assert!(err.to_string().contains("map to no axiom"), "{err}");
        // the document a chained command transforms keeps the rule's triples as
        // assertions, and the atom lists that map to no axiom leave it counted unmapped
        let (_, unmapped) = file.into_counted_document(&opts()).unwrap();
        assert!(unmapped.count > 0, "{unmapped:?}");
    }

    /// A predicate in the SWRL namespace that the ontology declares an annotation property
    /// is read with the terminology, and its triple maps to an annotation assertion, which
    /// a classification drops as having no logical content and the assertion stream never
    /// sees. Every classification of the store and of the file still counts that triple as
    /// unmapped and answers incomplete, the default as much as the terminology alone and
    /// the kept run's repeat, and a strict run refuses it, while the document of a chained
    /// transformation keeps the statement.
    #[test]
    fn a_swrl_predicate_declared_an_annotation_property_leaves_a_classification_incomplete() {
        const BODY: &str = ":A a owl:Class .
            swrl:body a owl:AnnotationProperty .
            :rule swrl:body rdf:nil .";
        let statement = format!(
            "<{}> <http://www.w3.org/2003/11/swrl#body> <http://www.w3.org/1999/02/22-rdf-syntax-ns#nil>",
            ex("rule")
        );
        let incomplete = |k: &sparkles_owl::classify::Classification, what: &str| {
            assert!(!k.complete, "{what}");
            assert_eq!(k.stats.unmapped, 1, "{what}: {:?}", k.unmapped);
            assert_eq!(k.unmapped.triples.len(), 1, "{what}: {:?}", k.unmapped);
            assert_eq!(k.unmapped.triples[0].to_string(), statement, "{what}");
        };
        let strict = ClassifyRequest {
            strict: true,
            ..Default::default()
        };
        let ds = Dataset::memory();
        ds.update(&format!(
            "{PREFIXES} PREFIX swrl: <http://www.w3.org/2003/11/swrl#> INSERT DATA {{ {BODY} }}"
        ))
        .unwrap();
        let h = ds.ontology();
        let req = OntologyRequest::default();
        // Terminology and assertions keep independent slots (item 590); both see the
        // SWRL rule triple as unmapped and reuse their own kept publication on repeat.
        let first = h
            .classify(&req, &ClassifyRequest::default(), &opts())
            .unwrap();
        incomplete(&first.classification, "default");
        assert!(first.retained && !first.reused);
        let tbox = h.classify(&req, &terminology(), &opts()).unwrap();
        incomplete(&tbox.classification, "terminology");
        assert!(tbox.retained && !tbox.reused, "terminology");
        assert_ne!(tbox.publication.id, first.publication.id, "terminology");
        let tbox_again = h.classify(&req, &terminology(), &opts()).unwrap();
        incomplete(&tbox_again.classification, "terminology repeat");
        assert!(
            tbox_again.retained && tbox_again.reused,
            "terminology repeat"
        );
        assert_eq!(tbox_again.publication.id, tbox.publication.id);
        let again = h
            .classify(&req, &ClassifyRequest::default(), &opts())
            .unwrap();
        incomplete(&again.classification, "default after the kept run");
        assert!(again.retained && again.reused, "default after the kept run");
        assert_eq!(
            again.publication.id, first.publication.id,
            "default after the kept run"
        );
        let Err(err) = h.classify(&req, &strict, &opts()) else {
            panic!("a strict classification of the store answered");
        };
        assert!(err.to_string().contains("map to no axiom"), "{err}");

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("declared.ttl");
        std::fs::write(
            &path,
            format!(
                "@prefix : <http://ex.org/> .
                 @prefix owl: <http://www.w3.org/2002/07/owl#> .
                 @prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .
                 @prefix swrl: <http://www.w3.org/2003/11/swrl#> .
                 {BODY}\n"
            ),
        )
        .unwrap();
        let file = super::file::OntologyFile::read(&path, &req, 1)
            .unwrap()
            .expect("turtle file reads directly");
        for (what, c) in [
            ("file default", ClassifyRequest::default()),
            ("file terminology", terminology()),
        ] {
            let out = file.classify(&c, &opts()).unwrap();
            incomplete(&out.classification, what);
        }
        let Err(err) = file.classify(&strict, &opts()) else {
            panic!("a strict classification of the file answered");
        };
        assert!(err.to_string().contains("map to no axiom"), "{err}");
        // the document of a chained transformation keeps the statement
        let (doc, _) = file.into_counted_document(&opts()).unwrap();
        assert!(
            doc.axioms.iter().any(|a| matches!(
                &a.kind,
                AxiomKind::AnnotationAssertion(p, _, _)
                    if p.as_str() == "http://www.w3.org/2003/11/swrl#body"
            )),
            "{:?}",
            doc.axioms
        );
    }

    /// The triples of SWRL rules that the terminology mapped to axioms count in full, after
    /// the terminology's own unmapped triples, and a report lists the first hundred, here
    /// with fewer and with more than a hundred of the terminology's own before them, in a
    /// store, a Turtle file and a functional-style file, which holds no triples.
    #[test]
    fn the_triples_of_many_swrl_statements_count_in_full_and_list_a_hundred() {
        const RULES: usize = 150;
        let listed = sparkles_owl::classify::UNMAPPED_LISTED;
        let body = "http://www.w3.org/2003/11/swrl#body";
        let domain = "http://www.w3.org/2000/01/rdf-schema#domain";
        let check = |k: &sparkles_owl::classify::Classification, own: usize, what: &str| {
            assert!(!k.complete, "{what}");
            assert_eq!(k.unmapped.count, own + RULES, "{what}");
            assert_eq!(k.stats.unmapped, own + RULES, "{what}");
            assert_eq!(k.unmapped.triples.len(), listed, "{what}");
            assert!(k.unmapped.truncated, "{what}");
            let predicates: Vec<&str> = k
                .unmapped
                .triples
                .iter()
                .map(|t| t.predicate.as_str())
                .collect();
            let first = own.min(listed);
            assert!(predicates[..first].iter().all(|p| *p == domain), "{what}");
            assert!(predicates[first..].iter().all(|p| *p == body), "{what}");
        };
        for own in [60, 120] {
            let mut ttl = String::from(":A a owl:Class . swrl:body a owl:AnnotationProperty .\n");
            for i in 0..own {
                // a domain of an undeclared property maps to no axiom
                ttl.push_str(&format!(":p{i} rdfs:domain :A .\n"));
            }
            for i in 0..RULES {
                ttl.push_str(&format!(":rule{i} swrl:body rdf:nil .\n"));
            }
            let ds = Dataset::memory();
            ds.update(&format!(
                "{PREFIXES} PREFIX swrl: <http://www.w3.org/2003/11/swrl#> INSERT DATA {{ {ttl} }}"
            ))
            .unwrap();
            let h = ds.ontology();
            let req = OntologyRequest::default();
            for (what, c) in [
                ("store default", ClassifyRequest::default()),
                ("store terminology", terminology()),
                ("store repeat", ClassifyRequest::default()),
            ] {
                let out = h.classify(&req, &c, &opts()).unwrap();
                check(&out.classification, own, &format!("{what} {own}"));
            }
            // the store keeps the count and a sample no larger than a report lists
            let opened = h.open(&req, &opts()).unwrap();
            let rules = opened.ontology.rule_triples(&opts()).unwrap();
            assert_eq!(rules.count, RULES, "{own}");
            assert_eq!(rules.sample.len(), listed, "{own}");
            assert!(rules.sample.capacity() <= listed, "{own}");
            assert!(
                rules
                    .sample
                    .iter()
                    .all(|i| opened.ontology.triples[*i].predicate.as_str() == body),
                "{own}"
            );
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("many.ttl");
            std::fs::write(
                &path,
                format!(
                    "@prefix : <http://ex.org/> .
                     @prefix owl: <http://www.w3.org/2002/07/owl#> .
                     @prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .
                     @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
                     @prefix swrl: <http://www.w3.org/2003/11/swrl#> .
                     {ttl}"
                ),
            )
            .unwrap();
            let file = super::file::OntologyFile::read(&path, &req, 1)
                .unwrap()
                .expect("turtle file reads directly");
            for c in [ClassifyRequest::default(), terminology()] {
                let out = file.classify(&c, &opts()).unwrap();
                check(&out.classification, own, &format!("turtle file {own}"));
            }
        }
        let mut ofn = String::from(
            "Prefix(:=<http://ex.org/>)
Prefix(rdf:=<http://www.w3.org/1999/02/22-rdf-syntax-ns#>)
Prefix(swrl:=<http://www.w3.org/2003/11/swrl#>)
Ontology(<http://ex.org/o>
Declaration(Class(:A))
Declaration(AnnotationProperty(swrl:body))
",
        );
        for i in 0..RULES {
            ofn.push_str(&format!(
                "AnnotationAssertion(swrl:body :rule{i} rdf:nil)\n"
            ));
        }
        ofn.push_str(")\n");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("many.ofn");
        std::fs::write(&path, ofn).unwrap();
        let file = super::file::OntologyFile::read(&path, &OntologyRequest::default(), 1)
            .unwrap()
            .expect("functional-style file reads directly");
        assert!(file.ontology.triples.is_empty());
        for c in [ClassifyRequest::default(), terminology()] {
            let out = file.classify(&c, &opts()).unwrap();
            check(&out.classification, 0, "functional-style file");
        }
    }

    /// A classification of a file finds and copies the triples of SWRL rules that the
    /// terminology mapped to axioms under the request's memory budget, so a statement
    /// whose copy is larger than the budget is refused, in a Turtle file and in a
    /// functional-style one, which holds no triples, rather than copied outside the
    /// budget. The same budget classifies the same statement with a small value.
    #[test]
    fn a_file_classification_charges_the_triples_of_swrl_statements() {
        let capped = QueryOptions {
            max_memory_bytes: Some(2 << 20),
            ..opts()
        };
        let dir = tempfile::tempdir().unwrap();
        let big = "x".repeat(8 << 20);
        for value in [big.as_str(), "small"] {
            let ttl = dir.path().join("rule.ttl");
            std::fs::write(
                &ttl,
                format!(
                    "@prefix : <http://ex.org/> .
                     @prefix owl: <http://www.w3.org/2002/07/owl#> .
                     @prefix swrl: <http://www.w3.org/2003/11/swrl#> .
                     :A a owl:Class . swrl:body a owl:AnnotationProperty .
                     :rule swrl:body \"{value}\" .\n"
                ),
            )
            .unwrap();
            let ofn = dir.path().join("rule.ofn");
            std::fs::write(
                &ofn,
                format!(
                    "Prefix(:=<http://ex.org/>)
Prefix(swrl:=<http://www.w3.org/2003/11/swrl#>)
Ontology(<http://ex.org/o>
Declaration(Class(:A))
Declaration(AnnotationProperty(swrl:body))
AnnotationAssertion(swrl:body :rule \"{value}\")
)
"
                ),
            )
            .unwrap();
            // the statement as an annotation of the ontology, which the header holds
            let header = dir.path().join("header.ofn");
            std::fs::write(
                &header,
                format!(
                    "Prefix(:=<http://ex.org/>)
Prefix(swrl:=<http://www.w3.org/2003/11/swrl#>)
Ontology(<http://ex.org/o>
Annotation(swrl:body \"{value}\")
Declaration(Class(:A))
Declaration(AnnotationProperty(swrl:body))
)
"
                ),
            )
            .unwrap();
            for path in [&ttl, &ofn, &header] {
                let what = format!("{} {}", path.display(), value.len());
                let file = super::file::OntologyFile::read(path, &OntologyRequest::default(), 1)
                    .unwrap()
                    .expect("the file reads directly");
                let axioms = file.ontology.triples.is_empty();
                super::super::classify::RULE_COPIES.with(|n| n.set(0));
                let out = file.classify(&ClassifyRequest::default(), &capped);
                let copies = super::super::classify::RULE_COPIES.with(|n| n.get());
                if value.len() < 1024 {
                    let out = out.unwrap();
                    assert!(!out.classification.complete, "{what}");
                    assert_eq!(out.classification.unmapped.count, 1, "{what}");
                    if axioms {
                        assert_eq!(copies, 1, "{what}");
                    }
                } else {
                    assert!(
                        matches!(&out, Err(Error::BudgetExceeded(b)) if b.kind == crate::BudgetKind::Memory),
                        "{what}: {:?}",
                        out.as_ref().err()
                    );
                    // the oversized statement was refused before any copy of it was made
                    assert_eq!(copies, 0, "{what}");
                }
            }
        }
    }

    /// Two annotation assertions that differ only in their annotations write the same
    /// triple, which a graph holds once. A classification of the functional-style file
    /// counts and lists it once, as a classification of the same axioms in Turtle does,
    /// where each annotation is a reification of that one triple.
    #[test]
    fn a_swrl_triple_that_two_annotated_axioms_write_counts_once() {
        let dir = tempfile::tempdir().unwrap();
        let ofn = dir.path().join("twice.ofn");
        std::fs::write(
            &ofn,
            "Prefix(:=<http://ex.org/>)
Prefix(rdf:=<http://www.w3.org/1999/02/22-rdf-syntax-ns#>)
Prefix(rdfs:=<http://www.w3.org/2000/01/rdf-schema#>)
Prefix(swrl:=<http://www.w3.org/2003/11/swrl#>)
Ontology(<http://ex.org/o>
Declaration(Class(:A))
Declaration(AnnotationProperty(swrl:body))
AnnotationAssertion(Annotation(rdfs:label \"one\") swrl:body :rule rdf:nil)
AnnotationAssertion(Annotation(rdfs:label \"two\") swrl:body :rule rdf:nil)
)
",
        )
        .unwrap();
        let ttl = dir.path().join("twice.ttl");
        std::fs::write(
            &ttl,
            "@prefix : <http://ex.org/> .
             @prefix owl: <http://www.w3.org/2002/07/owl#> .
             @prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .
             @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
             @prefix swrl: <http://www.w3.org/2003/11/swrl#> .
             :A a owl:Class . swrl:body a owl:AnnotationProperty .
             :rule swrl:body rdf:nil .
             [] a owl:Axiom ; owl:annotatedSource :rule ; owl:annotatedProperty swrl:body ;
                owl:annotatedTarget rdf:nil ; rdfs:label \"one\" .
             [] a owl:Axiom ; owl:annotatedSource :rule ; owl:annotatedProperty swrl:body ;
                owl:annotatedTarget rdf:nil ; rdfs:label \"two\" .
",
        )
        .unwrap();
        let statement = format!(
            "<{}> <http://www.w3.org/2003/11/swrl#body> <http://www.w3.org/1999/02/22-rdf-syntax-ns#nil>",
            ex("rule")
        );
        for path in [&ofn, &ttl] {
            let what = path.display().to_string();
            let file = super::file::OntologyFile::read(path, &OntologyRequest::default(), 1)
                .unwrap()
                .expect("the file reads directly");
            for c in [ClassifyRequest::default(), terminology()] {
                let k = file.classify(&c, &opts()).unwrap().classification;
                assert!(!k.complete, "{what}");
                assert_eq!(k.unmapped.count, 1, "{what}: {:?}", k.unmapped);
                assert_eq!(k.unmapped.triples.len(), 1, "{what}: {:?}", k.unmapped);
                assert_eq!(k.unmapped.triples[0].to_string(), statement, "{what}");
            }
        }
    }

    /// A request that finds another searching the store's ontology for the triples of
    /// SWRL rules waits for it rather than searching too, and stops waiting at its
    /// deadline, which it would not reach if it searched itself. A later request searches
    /// once the other is gone.
    #[test]
    fn a_request_waiting_for_the_search_of_swrl_triples_can_be_cancelled() {
        let ds = Dataset::memory();
        ds.update(&format!(
            "{PREFIXES} PREFIX swrl: <http://www.w3.org/2003/11/swrl#> INSERT DATA {{
                :A a owl:Class . swrl:body a owl:AnnotationProperty . :rule swrl:body rdf:nil .
            }}"
        ))
        .unwrap();
        let opened = ds
            .ontology()
            .open(&OntologyRequest::default(), &opts())
            .unwrap();
        let shared = &opened.ontology;
        {
            let _searching = shared.rules_search.lock();
            let soon = QueryOptions {
                deadline: Some(std::time::Instant::now() + std::time::Duration::from_millis(50)),
                ..opts()
            };
            let out = shared.rule_triples(&soon);
            assert!(matches!(out, Err(Error::Timeout)), "{:?}", out.err());
            assert!(shared.rules.get().is_none());
        }
        let rules = shared.rule_triples(&opts()).unwrap();
        assert_eq!(rules.count, 1);
        assert_eq!(rules.sample.len(), 1);
    }

    /// A waiter that times out on `rules_search`, passes its control check, and is then
    /// cancelled or passes its deadline while the searcher finishes publishing `rules`
    /// must still stop with its error rather than returning the newly published result.
    #[test]
    fn a_waiter_for_swrl_triples_respects_cancellation_and_deadline_when_publication_arrives() {
        use std::sync::atomic::{AtomicBool, Ordering};
        const CHANNEL_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

        struct HookGuard;
        impl Drop for HookGuard {
            fn drop(&mut self) {
                AFTER_RULES_WAIT_CHECK.with(|h| {
                    let _ = h.borrow_mut().take();
                });
                TEST_NOW.with(|c| c.set(None));
            }
        }

        let make = || {
            let ds = Dataset::memory();
            ds.update(&format!(
                "{PREFIXES} PREFIX swrl: <http://www.w3.org/2003/11/swrl#> INSERT DATA {{
                    :A a owl:Class . swrl:body a owl:AnnotationProperty . :rule swrl:body rdf:nil .
                }}"
            ))
            .unwrap();
            ds.ontology()
                .open(&OntologyRequest::default(), &opts())
                .unwrap()
                .ontology
        };

        let spawn_searcher = |shared: Arc<SharedOntology>| {
            let (locked_tx, locked_rx) = std::sync::mpsc::channel();
            let (publish_tx, publish_rx) = std::sync::mpsc::channel();
            let (done_tx, done_rx) = std::sync::mpsc::channel();
            let searcher = std::thread::spawn(move || {
                let guard = shared.rules_search.lock();
                if locked_tx.send(()).is_err() {
                    return;
                }
                if publish_rx.recv_timeout(CHANNEL_WAIT).is_err() {
                    return;
                }
                let found =
                    classify::rule_triples_of(&shared.value, &QueryOptions::default()).unwrap();
                let _ = shared.rules.get_or_init(|| found);
                drop(guard);
                let _ = done_tx.send(());
            });
            locked_rx.recv_timeout(CHANNEL_WAIT).unwrap();
            (searcher, publish_tx, done_rx)
        };

        // Case 1: caller cancellation arrives while publication finishes.
        {
            let shared = make();
            let (searcher, publish_tx, done_rx) = spawn_searcher(Arc::clone(&shared));

            let cancel = Arc::new(AtomicBool::new(false));
            let hook_ran = Arc::new(AtomicBool::new(false));
            let hook_cancel = Arc::clone(&cancel);
            let hook_flag = Arc::clone(&hook_ran);
            let hook_guard = HookGuard;
            AFTER_RULES_WAIT_CHECK.with(|h| {
                *h.borrow_mut() = Some(Box::new(move || {
                    publish_tx.send(()).unwrap();
                    done_rx.recv_timeout(CHANNEL_WAIT).unwrap();
                    hook_cancel.store(true, Ordering::Relaxed);
                    hook_flag.store(true, Ordering::Relaxed);
                }));
            });
            let cancelled = QueryOptions {
                cancel: Some(cancel),
                ..opts()
            };
            let out = shared.rule_triples(&cancelled);
            // Release any untaken hook (dropping `publish_tx`) before joining the searcher.
            drop(hook_guard);
            searcher.join().unwrap();
            assert!(hook_ran.load(Ordering::Relaxed));
            assert!(shared.rules.get().is_some());
            assert!(matches!(out, Err(Error::Cancelled)), "{:?}", out.err());
            let rules = shared.rule_triples(&opts()).unwrap();
            assert_eq!(rules.count, 1);
            assert_eq!(rules.sample.len(), 1);
        }

        // Case 2: caller deadline expires deterministically at the hook while publication
        // finishes, so scheduler delays cannot expire the deadline before the hook runs.
        {
            let shared = make();
            let (searcher, publish_tx, done_rx) = spawn_searcher(Arc::clone(&shared));

            let base = std::time::Instant::now();
            let deadline = base + std::time::Duration::from_secs(60);
            let hook_ran = Arc::new(AtomicBool::new(false));
            let hook_flag = Arc::clone(&hook_ran);
            let hook_guard = HookGuard;
            TEST_NOW.with(|c| c.set(Some(base)));
            AFTER_RULES_WAIT_CHECK.with(|h| {
                *h.borrow_mut() = Some(Box::new(move || {
                    publish_tx.send(()).unwrap();
                    done_rx.recv_timeout(CHANNEL_WAIT).unwrap();
                    TEST_NOW.with(|c| c.set(Some(deadline)));
                    hook_flag.store(true, Ordering::Relaxed);
                }));
            });
            let timed = QueryOptions {
                deadline: Some(deadline),
                ..opts()
            };
            let out = shared.rule_triples(&timed);
            // Release any untaken hook (dropping `publish_tx`) and restore the clock
            // before joining the searcher.
            drop(hook_guard);
            searcher.join().unwrap();
            assert!(hook_ran.load(Ordering::Relaxed));
            assert!(shared.rules.get().is_some());
            assert!(matches!(out, Err(Error::Timeout)), "{:?}", out.err());
            let rules = shared.rule_triples(&opts()).unwrap();
            assert_eq!(rules.count, 1);
            assert_eq!(rules.sample.len(), 1);
        }
    }

    /// An assertion triple that maps to no axiom, here a class assertion of a blank node
    /// that no triple describes, leaves the default assertion-inclusive run incomplete and
    /// kept in its own slot separate from the terminology-only slot.
    #[test]
    fn an_unmapped_assertion_makes_the_default_run_read_the_assertions() {
        let ds = dataset(&format!("{ONTO} :x a [] ."));
        let h = ds.ontology();
        let req = OntologyRequest::default();
        let cold = h
            .classify(&req, &ClassifyRequest::default(), &opts())
            .unwrap();
        assert!(cold.retained && !cold.reused);
        assert!(cold.publication.metadata().assertions);
        assert!(!cold.classification.complete && cold.classification.stats.unmapped > 0);
        let tbox = h.classify(&req, &terminology(), &opts()).unwrap();
        assert!(tbox.retained && !tbox.classification.complete);
        let kept = h
            .classify(&req, &ClassifyRequest::default(), &opts())
            .unwrap();
        assert!(kept.retained && kept.reused);
        assert!(kept.publication.metadata().assertions);
        assert_eq!(kept.publication.id, cold.publication.id);
        assert_ne!(kept.publication.id, tbox.publication.id);
        assert!(!kept.classification.complete && kept.classification.stats.unmapped > 0);
    }

    /// A default run decodes the assertions it reads to decide whether they add nothing to
    /// the terminology under the request's memory budget, as its own read of them does,
    /// so an oversized assertion is refused before it is decoded, not after a decode
    /// outside the budget. The same budget classifies the terminology without it.
    #[test]
    fn the_scan_of_the_assertions_decodes_under_the_memory_budget() {
        let capped = QueryOptions {
            max_memory_bytes: Some(2 << 20),
            ..opts()
        };
        let req = OntologyRequest::default();
        let small = dataset(ONTO);
        let fits = small
            .ontology()
            .classify(&req, &ClassifyRequest::default(), &capped)
            .unwrap();
        assert!(fits.classification.complete);
        let big = "x".repeat(8 << 20);
        let ds = dataset(&format!("{ONTO} :x :note \"{big}\" ."));
        super::super::UNADMITTED_DECODES.with(|n| n.set(0));
        let out = ds
            .ontology()
            .classify(&req, &ClassifyRequest::default(), &capped);
        assert!(
            matches!(&out, Err(Error::BudgetExceeded(b)) if b.kind == crate::BudgetKind::Memory),
            "{:?}",
            out.err()
        );
        assert_eq!(super::super::UNADMITTED_DECODES.with(|n| n.get()), 0);
    }

    #[test]
    fn assertions_can_make_the_ontology_inconsistent() {
        let ds = dataset(&format!(
            "{ONTO} :Cell owl:disjointWith :Organelle . :x a :Cell , :Organelle ."
        ));
        let h = ds.ontology();
        let req = OntologyRequest::default();
        let tbox = h.classify(&req, &terminology(), &opts()).unwrap();
        assert!(tbox.classification.consistent);
        let abox = ClassifyRequest {
            assertions: true,
            ..Default::default()
        };
        let all = h.classify(&req, &abox, &opts()).unwrap();
        assert!(!all.classification.consistent);
        assert!(!all.reused);
        // the terminology alone does not answer for the whole ontology, whose assertions
        // can make it inconsistent, so they count as left out
        use sparkles_owl::classify::{Consistency, Gap, NOT_READ};
        assert!(!tbox.classification.complete);
        assert!(tbox.classification.complete_for_taken);
        assert_eq!(tbox.classification.consistency, Consistency::Unknown);
        assert!(tbox.classification.incomplete.len() >= 4);
        assert!(matches!(
            &tbox.excluded[..],
            [e] if matches!(&e.gap, Gap::Outside { rule, .. } if rule == NOT_READ)
        ));
        let strict = ClassifyRequest {
            strict: true,
            ..terminology()
        };
        let err = h.classify(&req, &strict, &opts()).err().unwrap();
        assert!(
            err.to_string().contains("classify with the assertions"),
            "{err}"
        );
    }

    /// Any assertion the terminology alone did not read leaves the answer incomplete, even
    /// one that cannot change an answer, and a commit that adds the first one makes the
    /// kept answer incomplete too.
    #[test]
    fn any_assertion_not_read_leaves_the_terminology_incomplete() {
        use sparkles_owl::classify::{Consistency, Gap, NOT_READ};
        let ds = dataset(&format!("{ONTO} :Cell rdfs:subClassOf :Thing2 ."));
        let h = ds.ontology();
        let req = OntologyRequest::default();
        let first = h.classify(&req, &terminology(), &opts()).unwrap();
        assert!(first.classification.complete, "{:?}", first.excluded);
        assert!(first.excluded.is_empty());
        ds.update(&format!(
            "{PREFIXES} INSERT DATA {{ :size a owl:DatatypeProperty . :x a :Cell ; :partOf :y . :y :size 3 . }}"
        ))
        .unwrap();
        let c = h.classify(&req, &terminology(), &opts()).unwrap();
        assert!(!c.reused);
        assert!(!c.classification.complete && c.classification.complete_for_taken);
        assert_eq!(c.classification.consistency, Consistency::Unknown);
        assert!(
            matches!(&c.excluded[..], [e] if matches!(&e.gap, Gap::Outside { rule, .. } if rule == NOT_READ)),
            "{:?}",
            c.excluded
        );
        assert!(
            c.classification
                .incomplete
                .iter()
                .any(|k| k == &self::c("Cell"))
        );
        let strict = ClassifyRequest {
            strict: true,
            ..terminology()
        };
        assert!(h.classify(&req, &strict, &opts()).is_err());
        // with the assertions the same store is complete
        let all = ClassifyRequest {
            assertions: true,
            strict: true,
            ..Default::default()
        };
        let a = h.classify(&req, &all, &opts()).unwrap();
        assert!(a.classification.complete, "{:?}", a.excluded);
    }

    /// The patterns of ordinary published ontologies and their individuals map to axioms or
    /// to annotations, so they count no unmapped triple and leave the run complete: an
    /// ontology header with annotations, a version IRI and an import, annotations of
    /// classes, properties and individuals, deprecation, `owl:AllDifferent` and
    /// `owl:AllDisjointClasses` lists, negative property assertions and property chains.
    #[test]
    fn common_ontology_patterns_map_every_triple() {
        let body = ":o a owl:Ontology ; owl:versionIRI :o1 ; owl:versionInfo \"1\" ;
                rdfs:comment \"An ontology\" ; rdfs:seeAlso :doc ; owl:imports <http://ex.org/missing> .
            :doc a owl:NamedIndividual .
            :note a owl:AnnotationProperty . :note rdfs:subPropertyOf rdfs:comment .
            :A a owl:Class ; rdfs:label \"A\"@en ; :note \"n\" ; rdfs:isDefinedBy :o .
            :B a owl:Class ; rdfs:subClassOf :A ; owl:deprecated true .
            :C a owl:Class ; rdfs:subClassOf [ a owl:Restriction ; owl:onProperty :r ; owl:someValuesFrom :A ] .
            :D a owl:Class . :E a owl:Class .
            [] a owl:AllDisjointClasses ; owl:members ( :C :D :E ) .
            :r a owl:ObjectProperty ; rdfs:domain :A ; rdfs:range :A ; rdfs:label \"r\" .
            :s a owl:ObjectProperty ; owl:propertyChainAxiom ( :r :r ) .
            :d a owl:DatatypeProperty ; rdfs:range xsd:string .
            :x a owl:NamedIndividual , :A ; rdfs:label \"x\" ; rdfs:seeAlso :doc ; :r :y ; :d \"v\" .
            :y a owl:NamedIndividual , :C .
            :z a owl:NamedIndividual .
            [] a owl:AllDifferent ; owl:distinctMembers ( :x :y :z ) .
            [] a owl:NegativePropertyAssertion ; owl:sourceIndividual :x ;
                owl:assertionProperty :r ; owl:targetIndividual :z .
            :x owl:sameAs :x2 .";
        let ds = dataset(body);
        let h = ds.ontology();
        let o = h.open(&OntologyRequest::default(), &opts()).unwrap();
        assert!(o.ontology.unmapped.is_empty(), "{:?}", o.ontology.unmapped);
        let c = h
            .classify(
                &OntologyRequest::default(),
                &ClassifyRequest {
                    assertions: true,
                    ..Default::default()
                },
                &opts(),
            )
            .unwrap();
        let k = &c.classification;
        assert_eq!(k.stats.unmapped, 0);
        assert!(k.complete, "{:?}", c.excluded);
    }

    /// More unmapped triples than the answer lists: it keeps the first
    /// [`UNMAPPED_LISTED`](sparkles_owl::classify::UNMAPPED_LISTED) in a stable order,
    /// counts them all and says that the list is truncated, on the wire too.
    #[test]
    fn a_long_list_of_unmapped_triples_is_truncated() {
        use sparkles_owl::classify::UNMAPPED_LISTED;
        let n = UNMAPPED_LISTED + 20;
        let body: String = (0..n)
            .map(|i| format!(":p{i} rdfs:domain :A . "))
            .chain([":A a owl:Class .".to_string()])
            .collect();
        let ds = dataset(&body);
        let run = || {
            ds.ontology()
                .classify(
                    &OntologyRequest::default(),
                    &ClassifyRequest::default(),
                    &opts(),
                )
                .unwrap()
        };
        let c = run();
        let k = &c.classification;
        assert_eq!(k.stats.unmapped, n);
        assert_eq!(k.unmapped.count, n);
        assert_eq!(k.unmapped.triples.len(), UNMAPPED_LISTED);
        assert!(k.unmapped.truncated);
        assert!(!k.complete);
        assert_eq!(
            run().classification.unmapped,
            k.unmapped,
            "the order is stable"
        );
        let j = wire::call(&ds, "classify", &json!({}), &opts()).unwrap();
        assert_eq!(j["unmappedTruncated"], true, "{}", j["unmappedTriples"]);
        assert_eq!(
            j["unmappedTriples"].as_array().unwrap().len(),
            UNMAPPED_LISTED
        );
        assert_eq!(j["stats"]["unmapped"], n);
        let first = &j["unmappedTriples"][0];
        assert!(
            first["predicate"] == "<http://www.w3.org/2000/01/rdf-schema#domain>"
                && first["object"] == format!("<{}>", ex("A"))
                && first["subject"]
                    .as_str()
                    .unwrap()
                    .starts_with("<http://ex.org/p"),
            "{first}"
        );
    }

    /// RDFS-style typings, `rdfs:Class` and `rdf:Property` without an OWL type, carry no
    /// logical content, so a classification counts no unmapped triple for them.
    #[test]
    fn rdfs_style_typings_count_no_unmapped_triple() {
        let ds = dataset(
            ":A a owl:Class . :q a rdf:Property . :t a rdfs:Class . :B a owl:Class .
            :B rdfs:subClassOf :A .",
        );
        let h = ds.ontology();
        let o = h.open(&OntologyRequest::default(), &opts()).unwrap();
        // the read reports the lone rdf:Property typing, as the DL profile check needs
        assert_eq!(o.ontology.unmapped.len(), 1, "{:?}", o.ontology.unmapped);
        let c = h
            .classify(
                &OntologyRequest::default(),
                &ClassifyRequest::default(),
                &opts(),
            )
            .unwrap();
        let k = &c.classification;
        assert_eq!(k.stats.unmapped, 0, "{:?}", k.unmapped);
        assert!(k.complete, "{:?}", c.excluded);
    }

    /// A triple that maps to no axiom, here the domain of a property that is not
    /// declared, leaves every classification incomplete, of the terminology alone and
    /// with the assertions, and a commit that adds one makes the kept answer incomplete.
    #[test]
    fn a_triple_that_maps_to_no_axiom_leaves_the_answer_incomplete() {
        use sparkles_owl::classify::Consistency;
        let body = ":A a owl:Class . :B a owl:Class . :C a owl:Class .
            :A owl:disjointWith :B . :C rdfs:subClassOf :B .";
        let ds = dataset(body);
        let h = ds.ontology();
        let req = OntologyRequest::default();
        let first = h
            .classify(&req, &ClassifyRequest::default(), &opts())
            .unwrap();
        assert!(first.classification.complete && first.classification.stats.unmapped == 0);
        ds.update(&format!("{PREFIXES} INSERT DATA {{ :p rdfs:domain :A . }}"))
            .unwrap();
        for assertions in [false, true] {
            let c = h
                .classify(
                    &req,
                    &ClassifyRequest {
                        assertions,
                        ..Default::default()
                    },
                    &opts(),
                )
                .unwrap();
            let k = &c.classification;
            // terminology and assertions keep independent slots (item 590), so each
            // updates at the new commit and reuses on a repeat call
            assert!(!c.reused && c.retained, "assertions {assertions}");
            assert!(
                k.stats.unmapped > 0,
                "assertions {assertions}: {:?}",
                c.excluded
            );
            // the answer lists the triple, as the wire does
            let domain = format!(
                "<{}> <http://www.w3.org/2000/01/rdf-schema#domain> <{}>",
                ex("p"),
                ex("A")
            );
            assert!(
                k.unmapped.triples.iter().any(|t| t.to_string() == domain),
                "assertions {assertions}: {:?}",
                k.unmapped
            );
            assert!(!k.unmapped.truncated);
            assert!(
                !k.complete && k.complete_for_taken,
                "assertions {assertions}"
            );
            assert_eq!(
                k.consistency,
                Consistency::Unknown,
                "assertions {assertions}"
            );
            assert!(
                k.incomplete.contains(&self::c("C")),
                "assertions {assertions}"
            );
            let strict = ClassifyRequest {
                assertions,
                strict: true,
                ..Default::default()
            };
            let Err(err) = h.classify(&req, &strict, &opts()) else {
                panic!("assertions {assertions}: a strict run answered");
            };
            assert!(err.to_string().contains("map to no axiom"), "{err}");
        }
        // with the assertions that make it inconsistent through the domain
        ds.update(&format!(
            "{PREFIXES} INSERT DATA {{ :x :p :y . :x a :B . }}"
        ))
        .unwrap();
        let all = ClassifyRequest {
            assertions: true,
            ..Default::default()
        };
        let c = h.classify(&req, &all, &opts()).unwrap();
        assert!(!c.classification.complete);
        assert_ne!(c.classification.consistency, Consistency::Consistent);
    }

    #[test]
    fn the_json_operation_answers_counts_nodes_and_a_class() {
        // a maximum on a transitive property, which OWL 2 DL does not allow and the
        // classifier leaves out
        let ds = dataset(&format!(
            "{ONTO} :near a owl:ObjectProperty , owl:TransitiveProperty .
             :X rdfs:subClassOf [ a owl:Restriction ; owl:onProperty :near ;
                                  owl:maxCardinality 2 ] ."
        ));
        let j = wire::call(
            &ds,
            "classify",
            &json!({"about": ex("Nucleus"), "nodes": true, "limit": 2}),
            &opts(),
        )
        .unwrap();
        assert_eq!(j["consistent"], json!(true));
        assert_eq!(j["complete"], json!(false));
        assert_eq!(j["excludedCount"], json!(1));
        assert!(
            j["excluded"][0]["rule"]
                .as_str()
                .unwrap()
                .contains("Profiles")
        );
        assert_eq!(j["nodes"].as_array().unwrap().len(), 2);
        assert_eq!(j["next"], json!(2));
        let parents: Vec<&str> = j["class"]["parentClasses"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        assert_eq!(parents, vec![ex("CellPart"), ex("Organelle")]);
        assert!(matches!(
            wire::call(&ds, "classify", &json!({"about": ex("Nope")}), &opts()),
            Err(Error::NotFound(_))
        ));
        assert!(matches!(
            wire::call(&ds, "classify", &json!({"profiles": []}), &opts()),
            Err(Error::Invalid(_))
        ));
    }

    /// The ontology of item 603's partial answers in Turtle: chains of cases whose common
    /// subsumers hold, over existential and universal restrictions and an inverse role,
    /// large enough that a deadline stops the disjunctive rules part way. The inconsistent
    /// one gives every element a successor in a union of two empty classes.
    pub(crate) fn cases(n: usize, inconsistent: bool) -> String {
        let mut s = String::from(":r a owl:ObjectProperty . :s a owl:ObjectProperty .\n");
        let some = |p: &str, c: &str| {
            format!("[ a owl:Restriction ; owl:onProperty {p} ; owl:someValuesFrom {c} ]")
        };
        for i in 0..n {
            let (b, d) = ((7 * i + 3) % n, (13 * i + 5) % n);
            s.push_str(&format!(
                ":C{i} a owl:Class ; rdfs:subClassOf [ owl:unionOf ( :B{i} :E{i} ) ] .
                 :B{i} rdfs:subClassOf :K{i} , :C{b} . :E{i} rdfs:subClassOf :K{i} .
                 :K{i} rdfs:subClassOf {} .
                 :E{i} rdfs:subClassOf [ a owl:Restriction ;
                     owl:onProperty [ owl:inverseOf :r ] ; owl:allValuesFrom :F{d} ] .
                 {} rdfs:subClassOf :G{b} .\n",
                some(":r", &format!(":C{d}")),
                some(":r", &format!(":F{i}")),
            ));
        }
        if inconsistent {
            s.push_str(&format!(
                "owl:Thing rdfs:subClassOf {} .
                 :N1 rdfs:subClassOf owl:Nothing . :N2 rdfs:subClassOf :N3 .
                 :N3 owl:disjointWith :N2 .\n",
                some(":s", "[ owl:unionOf ( :N1 :N2 ) ]"),
            ));
        }
        s
    }

    fn partial_request() -> ClassifyRequest {
        ClassifyRequest {
            partial: true,
            threads: 1,
            ..Default::default()
        }
    }

    /// The pairs of named classes the taxonomy puts one below the other.
    fn pairs(t: &sparkles_owl::classify::Taxonomy) -> BTreeSet<(String, String)> {
        let mut out = BTreeSet::new();
        for x in t.classes() {
            let Some(n) = t.node_of(x) else { continue };
            for a in t.ancestors(n) {
                for y in &t.node(a).classes {
                    out.insert((x.as_str().to_string(), y.as_str().to_string()));
                }
            }
        }
        out
    }

    /// Checks one answer under a deadline against the full one, in Rust and in its JSON,
    /// and answers whether it was partial and its consistency.
    fn check_answer(
        ds: &Dataset,
        part: &classify::Classified,
        full: &classify::Classified,
    ) -> (bool, &'static str) {
        let read = part.opened.view();
        let j = wire::classification_body(
            "ds",
            &wire::ClassificationView {
                read: &read,
                classification: &part.classification,
                excluded: &part.excluded,
                reused: part.reused,
                written: None,
            },
            &OntologyRequest::default(),
            &crate::owl::ofn::Renderer::new(ds.prefixes()),
            &wire::ClassifyQuery {
                limit: wire::MAX_LIMIT,
                ..Default::default()
            },
        )
        .unwrap();
        let cl = &part.classification;
        let got = pairs(&cl.taxonomy);
        let want = pairs(&full.classification.taxonomy);
        // every subsumption holds in an inconsistent ontology
        let everything = !full.classification.consistent;
        assert!(
            everything || got.is_subset(&want),
            "a partial answer has more"
        );
        assert_eq!(j["tier"], json!("disjunctive"));
        assert_eq!(j["partial"], json!(!cl.complete_for_taken));
        assert_eq!(j["complete"], json!(part.complete()));
        assert_eq!(j["incompleteCount"], json!(cl.incomplete.len()));
        let consistency = j["consistency"].as_str().unwrap();
        // A deadline that stops the modules' pass after the saturation answers in full
        // for the axioms it took, with every class open and the consistency unknown. It
        // is answered but not partial.
        if cl.complete_for_taken && cl.stats.coverage_stopped {
            assert!(!part.complete());
            assert_eq!(consistency, "unknown");
            for x in full.classification.taxonomy.classes() {
                if *x != Class::thing() && *x != Class::nothing() {
                    assert!(
                        cl.incomplete.binary_search(x).is_ok(),
                        "{x:?} is complete after a stopped modules' pass"
                    );
                }
            }
            return (false, "unknown");
        }
        if cl.complete_for_taken {
            assert!(everything || got == want);
            assert!(part.complete());
            assert_eq!(j["incomplete"], json!([]));
            assert_ne!(consistency, "unknown");
            return (
                false,
                if full.classification.consistent {
                    "consistent"
                } else {
                    "inconsistent"
                },
            );
        }
        assert!(
            !part.complete(),
            "a partial answer is presented as complete"
        );
        let listed: Vec<&str> = j["incomplete"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        let open: BTreeSet<&str> = cl.incomplete.iter().map(|c| c.as_str()).collect();
        assert_eq!(listed.iter().copied().collect::<BTreeSet<_>>(), open);
        let contradiction = if full.classification.consistent {
            "inconsistent"
        } else {
            "consistent"
        };
        assert_ne!(consistency, contradiction);
        for x in full.classification.taxonomy.classes() {
            if *x == Class::thing() || *x == Class::nothing() {
                continue;
            }
            if consistency == "unknown" {
                assert!(
                    open.contains(x.as_str()),
                    "{x:?} is complete while the consistency is unknown"
                );
            }
            if open.contains(x.as_str()) {
                continue;
            }
            if everything {
                assert!(
                    cl.taxonomy.is_unsatisfiable(x),
                    "{x:?} is reported complete"
                );
                continue;
            }
            let above = |a: &BTreeSet<(String, String)>| -> Vec<String> {
                a.iter()
                    .filter(|(p, _)| p == x.as_str())
                    .map(|(_, q)| q.clone())
                    .collect()
            };
            assert_eq!(above(&got), above(&want), "{x:?} is reported complete");
        }
        let c = match consistency {
            "consistent" => "consistent",
            "inconsistent" => "inconsistent",
            _ => "unknown",
        };
        (true, c)
    }

    /// Finds the saturation of a classification by its deadline. The deadlines rise by 8
    /// percent from 2 ms until one of them gives an answer instead of a timeout, which
    /// has run out in the saturation, since that is the first part of a run that can stop
    /// with an answer. The step may be longer than the saturation, so the milliseconds
    /// between the last timeout and that answer are halved until they are one apart. The
    /// deadlines go on until twenty have answered or `limit` is reached. A ladder fixed
    /// from the time of a full run misses a saturation of some milliseconds on a loaded
    /// machine. `answers` runs a classification under a deadline and says whether it
    /// answered.
    fn deadline_ladder(
        limit: std::time::Duration,
        mut answers: impl FnMut(std::time::Duration) -> bool,
    ) {
        let limit = limit.as_millis().max(2000) as u64;
        let after = |ms: u64| ms + (ms * 8 / 100).max(1);
        let answered = std::cell::Cell::new(0);
        let mut run = |ms: u64| {
            let ok = answers(std::time::Duration::from_millis(ms));
            answered.set(answered.get() + ok as usize);
            ok
        };
        let (mut lo, mut ms) = (0, 2);
        while ms < limit && !run(ms) {
            lo = ms;
            ms = after(ms);
        }
        let mut hi = ms;
        while hi - lo > 1 {
            let mid = (lo + hi) / 2;
            if run(mid) {
                hi = mid;
            } else {
                lo = mid;
            }
        }
        while answered.get() < 20 && ms < limit {
            ms = after(ms);
            run(ms);
        }
    }

    /// Classifies the cases under deadlines that [`deadline_ladder`] finds, each on a
    /// dataset of its own, and answers the consistencies of the partial answers.
    fn under_deadlines(inconsistent: bool) -> Vec<&'static str> {
        let n = if cfg!(debug_assertions) { 120 } else { 400 };
        let body = cases(n, inconsistent);
        let req = OntologyRequest::default();
        let ds = dataset(&body);
        let t = std::time::Instant::now();
        let full = ds
            .ontology()
            .classify(
                &req,
                &ClassifyRequest {
                    threads: 1,
                    ..Default::default()
                },
                &opts(),
            )
            .unwrap();
        let took = t.elapsed();
        assert!(full.classification.complete);
        assert_eq!(full.classification.consistent, !inconsistent);
        assert_eq!(full.classification.stats.tier.as_str(), "disjunctive");
        let mut partial = Vec::new();
        deadline_ladder(took * 20, |timeout| {
            let ds = dataset(&body);
            let o = QueryOptions {
                timeout: Some(timeout),
                ..opts()
            };
            let Ok(part) = ds.ontology().classify(&req, &partial_request(), &o) else {
                return false;
            };
            let (p, c) = check_answer(&ds, &part, &full);
            if p {
                partial.push(c);
            }
            true
        });
        partial
    }

    /// Classifies the cases on one thread under memory budgets from a twentieth of the
    /// full run's peak to nearly all of it, each on a dataset of its own, and answers the
    /// consistencies of the partial answers. A run stops at the same place under the
    /// same budget on every machine, where a deadline stops it at a place that depends on
    /// the speed of the machine and its load, so this ladder is the proof that a stop
    /// can leave the consistency unknown.
    fn under_budgets(inconsistent: bool) -> Vec<&'static str> {
        let n = if cfg!(debug_assertions) { 120 } else { 400 };
        let body = cases(n, inconsistent);
        let req = OntologyRequest::default();
        let full = dataset(&body)
            .ontology()
            .classify(&req, &partial_request(), &opts())
            .unwrap();
        assert!(full.classification.complete);
        assert_eq!(full.classification.consistent, !inconsistent);
        assert_eq!(full.classification.stats.tier.as_str(), "disjunctive");
        let peak = full.classification.stats.peak_memory as u64;
        let mut partial = Vec::new();
        for k in 1..20 {
            let ds = dataset(&body);
            // These ceilings come from the classifier peak. Prepare the
            // input before exercising a stop during saturation.
            ds.ontology().open(&req, &opts()).unwrap();
            let o = QueryOptions {
                max_memory_bytes: Some(peak * k / 20),
                ..opts()
            };
            // A budget under the size of the classifier's index refuses the run.
            let Ok(part) = ds.ontology().classify(&req, &partial_request(), &o) else {
                continue;
            };
            // a budget past the one of the disjunctive rules runs the EL rules instead,
            // whose answer leaves the disjunctive axioms out and is no stop
            if !part.excluded.is_empty() {
                continue;
            }
            let (p, c) = check_answer(&ds, &part, &full);
            if p {
                partial.push(c);
            }
        }
        partial
    }

    #[test]
    fn a_deadline_answers_in_part_with_the_classes_it_leaves_open() {
        let seen = under_deadlines(false);
        assert!(!seen.is_empty(), "no deadline gave a partial answer");
        assert!(!seen.contains(&"inconsistent"));
        let seen = under_budgets(false);
        assert!(!seen.is_empty(), "no budget gave a partial answer");
        assert!(!seen.contains(&"inconsistent"));
    }

    #[test]
    fn a_stop_before_the_inconsistency_is_found_leaves_it_unknown() {
        let seen = under_budgets(true);
        assert!(
            seen.contains(&"unknown"),
            "no budget left the consistency unknown: {seen:?}"
        );
        // the deadlines check every answer, and a stop of the clock may or may not come
        // before the inconsistency is found
        under_deadlines(true);
    }

    #[test]
    fn the_json_operation_reports_a_complete_run_and_an_inconsistent_one() {
        let ds = dataset(ONTO);
        for partial in [false, true] {
            let j = wire::call(
                &ds,
                "classify",
                &json!({"partial": partial, "expansion": "eager"}),
                &opts(),
            )
            .unwrap();
            assert_eq!(j["complete"], json!(true));
            assert_eq!(j["partial"], json!(false));
            assert_eq!(j["consistency"], json!("consistent"));
            assert_eq!(j["incompleteCount"], json!(0));
            assert_eq!(j["incomplete"], json!([]));
            assert_eq!(j["tier"], json!("el"));
        }
        let bad = wire::call(&ds, "classify", &json!({"expansion": "greedy"}), &opts());
        assert!(matches!(bad, Err(Error::Invalid(_))), "{:?}", bad.err());
        let ds = dataset(&format!(
            "{ONTO} owl:Thing rdfs:subClassOf [ owl:unionOf ( :Cell :Organelle ) ] .
             :Cell rdfs:subClassOf owl:Nothing . :Organelle rdfs:subClassOf owl:Nothing ."
        ));
        let j = wire::call(&ds, "classify", &json!({"partial": true}), &opts()).unwrap();
        assert_eq!(j["consistent"], json!(false));
        assert_eq!(j["consistency"], json!("inconsistent"));
        assert_eq!(j["partial"], json!(false));
        assert_eq!(j["incompleteCount"], json!(0));
        assert_eq!(j["tier"], json!("disjunctive"));
    }

    #[test]
    fn a_cancellation_stops_a_classification_waiting_for_threads() {
        // Every slot of the algorithm pool is taken, so admission waits for one. A
        // cancellation source beside the options' flag, as the bindings give a partial
        // classification, is set before the call, so only admission can see it, and it
        // ends the wait at once instead of blocking until a slot frees.
        use sparkles_core::algo::{Control, pool};
        let held: Vec<pool::Par> = (0..pool::capacity())
            .map(|_| pool::Par::acquire(1, &Control::unlimited()).unwrap())
            .collect();
        let o = QueryOptions {
            cancel: Some(Arc::new(std::sync::atomic::AtomicBool::new(false))),
            cancellation: Some(crate::task::Cancellation::from_flags([Arc::new(
                std::sync::atomic::AtomicBool::new(true),
            )])),
            ..opts()
        };
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(classify::admit(1, &o).err());
        });
        let r = rx.recv_timeout(std::time::Duration::from_secs(10));
        drop(held);
        assert!(
            matches!(r, Ok(Some(Error::Cancelled))),
            "the cancellation did not end the wait for threads: {r:?}"
        );
    }

    #[test]
    fn a_partial_answer_is_not_kept_and_does_not_write() {
        let body = cases(if cfg!(debug_assertions) { 120 } else { 400 }, false);
        let req = OntologyRequest::default();
        let ds = dataset(&body);
        let writes = ClassifyRequest {
            target: Some(named("http://ex.org/taxonomy")),
            ..partial_request()
        };
        assert!(matches!(
            ds.ontology().classify(&req, &writes, &opts()),
            Err(Error::Invalid(_))
        ));
        // the first memory budget that answers in part, each on a dataset of its own, since
        // a budget stops the run at the same place on every machine
        let peak = dataset(&body)
            .ontology()
            .classify(&req, &partial_request(), &opts())
            .unwrap()
            .classification
            .stats
            .peak_memory as u64;
        let (ds, part) = (1..20)
            .find_map(|k| {
                let ds = dataset(&body);
                ds.ontology().open(&req, &opts()).unwrap();
                let o = QueryOptions {
                    max_memory_bytes: Some(peak * k / 20),
                    ..opts()
                };
                match ds.ontology().classify(&req, &partial_request(), &o) {
                    Ok(c) if !c.classification.complete_for_taken => Some((ds, c)),
                    _ => None,
                }
            })
            .expect("no budget answered in part");
        let h = ds.ontology();
        assert!(!part.complete());
        let next = h
            .classify(&req, &ClassifyRequest::default(), &opts())
            .unwrap();
        assert!(!next.reused, "a partial answer was kept");
        assert!(next.complete());
        let again = h.classify(&req, &partial_request(), &opts()).unwrap();
        assert!(again.reused && again.complete());
    }

    #[test]
    fn el_and_horn_partial_answers_under_budgets_and_non_retention() {
        let n = if cfg!(debug_assertions) { 50 } else { 150 };
        let mut el_body = String::from(
            ":r1 a owl:ObjectProperty . :r2 a owl:ObjectProperty . :s a owl:ObjectProperty .\n\
             :part a owl:ObjectProperty , owl:TransitiveProperty .\n\
             :s owl:propertyChainAxiom ( :r1 :r2 ) .\n",
        );
        for i in 0..n {
            let next = (i + 1) % n;
            el_body.push_str(&format!(
                ":A{i} a owl:Class ; rdfs:subClassOf :A{next} , [ a owl:Restriction ; owl:onProperty :r1 ; owl:someValuesFrom :B{i} ] .\n\
                 :B{i} a owl:Class ; rdfs:subClassOf [ a owl:Restriction ; owl:onProperty :r2 ; owl:someValuesFrom :C{next} ] .\n\
                 :C{i} a owl:Class ; rdfs:subClassOf [ a owl:Restriction ; owl:onProperty :part ; owl:someValuesFrom :P{next} ] .\n\
                 :P{i} a owl:Class ; rdfs:subClassOf [ a owl:Restriction ; owl:onProperty :part ; owl:someValuesFrom :P{next} ] .\n\
                 [ a owl:Restriction ; owl:onProperty :s ; owl:someValuesFrom :C{i} ] rdfs:subClassOf :D{i} .\n",
            ));
        }
        let mut horn_body = String::from(
            ":r a owl:ObjectProperty . :rinv a owl:ObjectProperty ; owl:inverseOf :r .\n",
        );
        let hn = if cfg!(debug_assertions) { 45 } else { 120 };
        for i in 0..hn {
            let b = (7 * i + 3) % hn;
            let d = (11 * i + 5) % hn;
            horn_body.push_str(&format!(
                ":H{i} a owl:Class ;\n\
                  rdfs:subClassOf [ a owl:Restriction ; owl:onProperty :r ; owl:someValuesFrom :M{i} ] ,\n\
                                  [ a owl:Restriction ; owl:onProperty :r ; owl:allValuesFrom :F{b} ] ,\n\
                                  [ a owl:Restriction ; owl:onProperty :r ; owl:maxCardinality 1 ] ,\n\
                                  [ a owl:Restriction ; owl:onProperty :r ; owl:someValuesFrom :G{d} ] .\n\
                 :M{i} a owl:Class ; rdfs:subClassOf [ a owl:Restriction ; owl:onProperty :rinv ; owl:allValuesFrom :Back{i} ] .\n",
            ));
        }

        let req = OntologyRequest::default();
        // Warm terminology only. The sweep sets the budget for a fresh classifier
        // and its staged axiom references. Cold decode has its own refusal test.
        let staging_bytes = |ds: &Dataset, assertions: bool| {
            let h = ds.ontology();
            let options = opts();
            let opened = h.open(&req, &options).unwrap();
            let work = super::classify::working(&options, &opened);
            let mut count = opened.ontology.axioms.len();
            if assertions {
                opened
                    .assertions(&options, |ax, _, _| {
                        if let Some(ax) = ax {
                            super::classify::stage_assertion(&work, &ax)?;
                            count += 1;
                        }
                        Ok(true)
                    })
                    .unwrap();
            }
            super::classify::stage_axioms(&work, count).unwrap();
            work.lock().bytes()
        };
        for (tier, body) in [("el", el_body), ("horn", horn_body)] {
            let full = dataset(&body)
                .ontology()
                .classify(&req, &partial_request(), &opts())
                .unwrap();
            assert!(full.complete());
            assert_eq!(full.classification.stats.tier.as_str(), tier);
            let peak = full.classification.stats.peak_memory as u64;
            let (ds, part) = (1..20)
                .find_map(|k| {
                    let ds = dataset(&body);
                    let staged = staging_bytes(&ds, false);
                    let o = QueryOptions {
                        max_memory_bytes: Some(staged + peak * k / 20),
                        ..opts()
                    };
                    match ds.ontology().classify(&req, &partial_request(), &o) {
                        Ok(c) if !c.classification.complete_for_taken => Some((ds, c)),
                        _ => None,
                    }
                })
                .unwrap_or_else(|| panic!("{tier}: no budget produced a partial answer"));
            assert!(!part.complete());
            assert_eq!(part.classification.stats.tier.as_str(), tier);
            assert!(!part.classification.stats.horn_over_budget);
            // Soundness: every emitted subsumption must hold in full.
            let got = pairs(&part.classification.taxonomy);
            let want = pairs(&full.classification.taxonomy);
            assert!(
                got.is_subset(&want),
                "{tier}: partial answer added unentailed pairs"
            );
            // Non-retention: partial answer is not published or cached.
            let kept_read = ds
                .ontology()
                .kept_classification(&req, &super::kept::KeptQuery::default(), &opts())
                .unwrap();
            assert_eq!(
                kept_read.status,
                super::kept::Status::Unavailable,
                "{tier}: partial answer must not be published to kept classification"
            );
            let next = ds
                .ontology()
                .classify(&req, &ClassifyRequest::default(), &opts())
                .unwrap();
            assert!(!next.reused, "{tier}: partial answer was kept");
            assert!(next.complete());
            // Target write with partial is rejected.
            let writes = ClassifyRequest {
                target: Some(named("http://ex.org/taxonomy")),
                ..partial_request()
            };
            assert!(matches!(
                ds.ontology().classify(&req, &writes, &opts()),
                Err(Error::Invalid(_))
            ));
            // Assertions + partial stops cleanly under a tight memory budget without
            // publishing a kept classification.
            let assert_body = format!(
                "{body}\n:ind0 a :{}0 .\n",
                if tier == "el" { "A" } else { "H" }
            );
            let assert_req = ClassifyRequest {
                assertions: true,
                ..partial_request()
            };
            let full_assert = dataset(&assert_body)
                .ontology()
                .classify(&req, &assert_req, &opts())
                .unwrap();
            assert!(full_assert.complete());
            let assert_peak = full_assert.classification.stats.peak_memory as u64;
            let (assert_ds, part_assert) = (1..20)
                .find_map(|k| {
                    let ds = dataset(&assert_body);
                    let staged = staging_bytes(&ds, true);
                    let o = QueryOptions {
                        max_memory_bytes: Some(staged + assert_peak * k / 20),
                        ..opts()
                    };
                    match ds.ontology().classify(&req, &assert_req, &o) {
                        Ok(c) if !c.classification.complete_for_taken => Some((ds, c)),
                        _ => None,
                    }
                })
                .unwrap_or_else(|| {
                    panic!("{tier}: no budget produced a partial answer with assertions=true")
                });
            assert!(!part_assert.complete());
            assert_eq!(part_assert.classification.stats.tier.as_str(), tier);
            assert!(!part_assert.classification.stats.horn_over_budget);
            assert!(
                pairs(&part_assert.classification.taxonomy)
                    .is_subset(&pairs(&full_assert.classification.taxonomy)),
                "{tier}: partial assertions answer added unentailed pairs"
            );
            assert_eq!(
                assert_ds
                    .ontology()
                    .kept_classification(&req, &super::kept::KeptQuery::default(), &opts())
                    .unwrap()
                    .status,
                super::kept::Status::Unavailable,
                "{tier}: partial assertions answer must not be published"
            );
        }
    }

    #[test]
    fn file_classification_complete_and_per_class_incomplete_on_wire_and_frame() {
        let body = cases(if cfg!(debug_assertions) { 120 } else { 400 }, false);
        let ttl = format!(
            "@prefix : <http://ex.org/> .\n\
             @prefix owl: <http://www.w3.org/2002/07/owl#> .\n\
             @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n{body}"
        );
        let dir = tempfile::tempdir().unwrap();
        let complete_path = dir.path().join("complete.ttl");
        std::fs::write(&complete_path, &ttl).unwrap();
        let req = OntologyRequest::default();

        let file = super::file::OntologyFile::read(&complete_path, &req, 1)
            .unwrap()
            .expect("turtle file reads directly");
        let full_file = file.classify(&partial_request(), &opts()).unwrap();
        assert!(full_file.complete());

        let peak = full_file.classification.stats.peak_memory as u64;
        let partial_file = (1..20)
            .find_map(|k| {
                let o = QueryOptions {
                    max_memory_bytes: Some(peak * k / 20),
                    ..opts()
                };
                match file.classify(&partial_request(), &o) {
                    Ok(c)
                        if !c.classification.complete_for_taken
                            && !c.classification.incomplete.is_empty() =>
                    {
                        Some(c)
                    }
                    _ => None,
                }
            })
            .expect("no budget gave a partial file classification");
        assert!(!partial_file.complete());

        // Excluded axioms also make FileClassification::complete() false.
        let excl_path = dir.path().join("excluded.ttl");
        std::fs::write(
            &excl_path,
            "@prefix : <http://ex.org/> .
             @prefix owl: <http://www.w3.org/2002/07/owl#> .
             @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
             :A a owl:Class . :B a owl:Class .
             :a a :A .
             :A rdfs:subClassOf :B .\n",
        )
        .unwrap();
        let excl_file = super::file::OntologyFile::read(&excl_path, &req, 1)
            .unwrap()
            .expect("turtle file reads directly");
        let excl_cls = excl_file.classify(&terminology(), &opts()).unwrap();
        assert!(!excl_cls.excluded.is_empty());
        assert!(!excl_cls.complete());

        // Partial dataset classification: check legacy `about` (even when `limit: 1` truncates
        // top-level `incomplete`) and `projection=frame`.
        let (ds, part) = (1..20)
            .find_map(|k| {
                let ds = dataset(&body);
                // These ceilings come from the classifier peak. Prepare the
                // input before exercising a stop during saturation.
                ds.ontology().open(&req, &opts()).unwrap();
                let o = QueryOptions {
                    max_memory_bytes: Some(peak * k / 20),
                    ..opts()
                };
                match ds.ontology().classify(&req, &partial_request(), &o) {
                    Ok(c)
                        if !c.classification.complete_for_taken
                            && c.classification.incomplete.len() > 1 =>
                    {
                        Some((ds, c))
                    }
                    _ => None,
                }
            })
            .expect("no budget answered in part with multiple incomplete classes");
        let open_iri = part
            .classification
            .incomplete
            .last()
            .unwrap()
            .as_str()
            .to_string();
        let renderer = crate::owl::ofn::Renderer::new(ds.prefixes());

        let legacy_open = wire::classify_body(
            "ds",
            &part,
            &req,
            &renderer,
            &wire::ClassifyQuery {
                about: Some(open_iri.clone()),
                limit: 1,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(legacy_open["incomplete"].as_array().unwrap().len(), 1);
        assert_ne!(legacy_open["incomplete"][0], json!(open_iri));
        assert_eq!(legacy_open["class"]["iri"], json!(open_iri));
        assert_eq!(legacy_open["class"]["incomplete"], json!(true));

        let frame_open = wire::classify_body(
            "ds",
            &part,
            &req,
            &renderer,
            &wire::ClassifyQuery {
                projection: Some(wire::ClassifyProjection::Frame),
                about: Some(open_iri.clone()),
                limit: 10,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(frame_open["frame"]["iri"], json!(open_iri));
        assert_eq!(frame_open["frame"]["incomplete"], json!(true));
        assert_eq!(frame_open["frame"]["outcome"]["partial"], json!(true));
        assert_eq!(frame_open["frame"]["outcome"]["complete"], json!(false));
        assert_eq!(frame_open["frame"]["retention"]["kept"], json!(false));
        assert!(frame_open["frame"]["retention"]["resultId"].is_null());

        // Complete classification reports `incomplete: false` on both legacy `about` and frame.
        let full = ds
            .ontology()
            .classify(&req, &ClassifyRequest::default(), &opts())
            .unwrap();
        let legacy_done = wire::classify_body(
            "ds",
            &full,
            &req,
            &renderer,
            &wire::ClassifyQuery {
                about: Some(open_iri.clone()),
                limit: 10,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(legacy_done["class"]["incomplete"], json!(false));

        let frame_done = wire::classify_body(
            "ds",
            &full,
            &req,
            &renderer,
            &wire::ClassifyQuery {
                projection: Some(wire::ClassifyProjection::Frame),
                about: Some(open_iri),
                limit: 10,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(frame_done["frame"]["incomplete"], json!(false));
        assert_eq!(frame_done["frame"]["outcome"]["partial"], json!(false));
        assert_eq!(frame_done["frame"]["outcome"]["complete"], json!(true));
    }
}

/// A minimum of three and a maximum of two `:r` to `:B` on `:A`, which only a run that
/// counts finds unsatisfiable.
const COUNTING_CLASH: &str = ":o a owl:Ontology .
    :A a owl:Class . :B a owl:Class . :r a owl:ObjectProperty .
    :A rdfs:subClassOf [ a owl:Restriction ; owl:onProperty :r ;
        owl:minQualifiedCardinality \"3\"^^xsd:nonNegativeInteger ; owl:onClass :B ] ,
      [ a owl:Restriction ; owl:onProperty :r ;
        owl:maxQualifiedCardinality \"2\"^^xsd:nonNegativeInteger ; owl:onClass :B ] .";

/// The default of counting (roadmap item 896): a classification through the handle takes
/// the number restrictions into its case analysis and answers in full.
#[test]
fn classification_counts_by_default() {
    let ds = dataset(COUNTING_CLASH);
    let answer = ds
        .ontology()
        .classify(
            &OntologyRequest::default(),
            &classify::ClassifyRequest::default(),
            &opts(),
        )
        .unwrap();
    assert!(answer.excluded.is_empty(), "{:?}", answer.excluded);
    assert!(answer.classification.complete);
    assert!(
        answer
            .classification
            .taxonomy
            .is_subclass(&Class::new(ex("A")), &Class::nothing())
    );
    assert!(
        !answer
            .classification
            .taxonomy
            .is_subclass(&Class::new(ex("B")), &Class::nothing())
    );
}

/// The default of rooted classification (roadmap item 823): a classification through the
/// handle takes individuals and unions together into the rooted run and answers in full.
#[test]
fn classification_is_rooted_by_default() {
    let ds = dataset(
        ":o a owl:Ontology .
        :K a owl:Class . :S a owl:Class . :D1 a owl:Class . :D2 a owl:Class . :Ans a owl:Class .
        :r a owl:ObjectProperty ; rdfs:subPropertyOf :s .
        :s a owl:ObjectProperty .
        :a a owl:NamedIndividual , :K .
        :K rdfs:subClassOf [ a owl:Restriction ; owl:onProperty :r ; owl:someValuesFrom :S ] .
        :S rdfs:subClassOf [ a owl:Class ; owl:unionOf ( :D1 :D2 ) ] .
        :D1 rdfs:subClassOf [ a owl:Restriction ; owl:onProperty [ owl:inverseOf :s ] ; owl:allValuesFrom :Ans ] .
        :D2 rdfs:subClassOf [ a owl:Restriction ; owl:onProperty [ owl:inverseOf :s ] ; owl:allValuesFrom :Ans ] .",
    );
    let answer = ds
        .ontology()
        .classify(
            &OntologyRequest::default(),
            &classify::ClassifyRequest {
                assertions: true,
                ..classify::ClassifyRequest::default()
            },
            &opts(),
        )
        .unwrap();
    assert!(answer.excluded.is_empty(), "{:?}", answer.excluded);
    assert!(answer.classification.complete);
    assert!(
        answer
            .classification
            .taxonomy
            .is_subclass(&Class::new(ex("K")), &Class::new(ex("Ans")))
    );
}

#[test]
fn ontology_size_limits_cold_and_cached_reads_and_honours_composed_cancellation() {
    let ds = dataset(":A a owl:Class . :B a owl:Class .");
    let req = OntologyRequest::default();
    let mut options = opts();
    for cached in [false, true] {
        options.max_ontology_triples = Some(1);
        assert!(
            matches!(ds.ontology().open(&req, &options), Err(Error::Component(e)) if e.code == "ontology-size")
        );
        options.max_ontology_triples = Some(2);
        assert_eq!(ds.ontology().open(&req, &options).unwrap().cached, cached);
    }
    options.cancellation = Some(crate::task::Cancellation::from_check(|| true));
    assert!(matches!(
        ds.ontology().open(&req, &options),
        Err(Error::Cancelled)
    ));
    let historical = OntologyRequest {
        at: Some(At::Head),
        ..req
    };
    assert!(matches!(
        ds.ontology().open(&historical, &options),
        Err(Error::Cancelled)
    ));
}

#[test]
fn ontology_mask_obeys_the_request_budget_and_live_controls() {
    let ds = dataset(":A a owl:Class . :a :p :b .");
    let req = OntologyRequest::default();
    let mut options = hiding(&ex("p"));
    let pool = crate::sparql::pool::QueryPool::new(64 << 20);
    options.pool = Some(pool.clone());
    let opened = ds.ontology().open(&req, &options).unwrap();
    assert!(opened.snapshot.has_mask());
    assert!(opened.inner.prepared.is_some());
    assert!(pool.granted() > 0);
    drop(opened);
    assert_eq!(pool.granted(), 0);

    // The request can afford the data, but cannot retain a large read policy.
    let mut tight = hiding(&ex(&"x".repeat(256 * 1024)));
    tight.max_memory_bytes = Some(128 * 1024);
    assert!(matches!(
        ds.ontology().open(&req, &tight),
        Err(Error::BudgetExceeded(_))
    ));
    tight.graphs = None;
    ds.ontology().open(&req, &tight).unwrap();

    let polls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    options.cancellation = Some(crate::task::Cancellation::from_check(move || {
        polls.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= 3
    }));
    assert!(matches!(
        read_view(&ds.store().snapshot(), &mut options),
        Err(Error::Cancelled)
    ));
    assert_eq!(pool.granted(), 0);
    options.cancellation = None;
    options.deadline = Some(Instant::now());
    assert!(matches!(
        ds.ontology().open(&req, &options),
        Err(Error::Timeout)
    ));
}

#[test]
fn terminology_gate_streams_mapped_assertions_without_retaining_witnesses() {
    let mut body = String::from(":A a owl:Class . ");
    for i in 0..4096 {
        body.push_str(&format!(":x{i} a :A . "));
    }
    let ds = dataset(&body);
    let opened = ds
        .ontology()
        .open(&OntologyRequest::default(), &opts())
        .unwrap();
    // Isolate the classification budget from the initial graph read.
    let options = QueryOptions {
        max_memory_bytes: Some(512 * 1024),
        ..opts()
    };
    let work = classify::file_working(&options);
    classify::check_terminology(&opened, &options, &work).unwrap();
}

#[test]
fn fetched_reads_enforce_policy_and_use_the_post_load_commit() {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/import.ttl", listener.local_addr().unwrap());
    let ds = dataset(&format!(":o a owl:Ontology ; owl:imports <{url}> ."));
    let before = ds.snapshot().commit;
    let req = OntologyRequest {
        imports: ImportMode::Fetch,
        ..Default::default()
    };
    let mut opts = QueryOptions::default();
    let h = ds.ontology();
    assert!(h.open(&req, &opts).is_err());
    opts.outbound.allow_private = true;
    let historical = OntologyRequest {
        at: Some(crate::history::At::Commit(before)),
        ..req.clone()
    };
    assert!(h.open(&historical, &opts).is_err());
    let mut restricted = opts.clone();
    restricted.graphs = Some(Arc::new(GraphAccess::graphs(Graphs::All, Graphs::All)));
    assert!(h.open(&req, &restricted).is_err());
    assert_eq!(ds.snapshot().commit, before);
    let service = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        let mut buf = [0; 4096];
        let n = stream.read(&mut buf).unwrap();
        assert!(buf[..n].starts_with(b"GET /import.ttl "));
        let body = "<urn:remote> a <http://www.w3.org/2002/07/owl#Class> .";
        write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: text/turtle\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
    });
    let opened = h.open(&req, &opts).unwrap();
    assert!(opened.snapshot.commit > before);
    service.join().unwrap();
    assert_eq!(opened.snapshot.commit, ds.snapshot().commit);
    assert_eq!(
        opened.summary().entities[&sparkles_owl::EntityKind::Class],
        1
    );
    let answer = wire::call(
        &ds,
        "entities",
        &serde_json::json!({"imports":"fetch"}),
        &opts,
    )
    .unwrap();
    assert_eq!(answer["fetchedImports"], serde_json::json!([]));
    assert_eq!(answer["commit"], opened.snapshot.commit);
}

/// Run with the N-Triples output of ui/scripts/perf-gen-taxon.mjs --classes 1000000.
#[test]
#[ignore = "requires SPARKLES_TAXON_MILLION and a large mapping budget"]
fn million_class_mapping_is_reused_within_the_cache_budget() {
    let path = std::env::var_os("SPARKLES_TAXON_MILLION").unwrap();
    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path()).unwrap();
    ds.load_file(path).unwrap();
    let h = ds.ontology();
    let req = OntologyRequest::default();
    let opts = QueryOptions::default();
    let first = h.open(&req, &opts).unwrap();
    eprintln!(
        "{} terminology triples, {} retained bytes",
        first.ontology.triples.len(),
        first.inner.retained_bytes
    );
    assert_eq!(first.summary().entities[&EntityKind::Class], 1_000_000);
    assert!(first.inner.retained_bytes <= CACHE_MAX_BYTES);
    let second = h.open(&req, &opts).unwrap();
    assert!(second.cached && Arc::ptr_eq(&first.inner, &second.inner));
}

/// Count actual network contacts. A final empty connection releases accept
/// even when the request was correctly refused before opening a socket.
fn with_import_server(test: impl FnOnce(&str)) -> usize {
    serve_imports(|_| {}, test)
}

fn serve_imports(before_reply: impl Fn(usize) + Send + 'static, test: impl FnOnce(&str)) -> usize {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let service = std::thread::spawn(move || {
        let mut requests = 0;
        loop {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .unwrap();
            let mut input = BufReader::new(&stream);
            let mut request = String::new();
            if input.read_line(&mut request).unwrap() == 0 {
                return requests;
            }
            for line in input.lines() {
                if line.unwrap().is_empty() {
                    break;
                }
            }
            requests += 1;
            before_reply(requests);
            if request.starts_with("GET /stall-") {
                if request.starts_with("GET /stall-body.ttl ") {
                    // Let codec detection finish and then stall the RDF reader.
                    let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/turtle\r\nContent-Length: 4096\r\nConnection: close\r\n\r\n<urn:s> <urn:p> <urn:o> .\n");
                }
                // Wait for the client to give up, bounded by the socket timeout.
                let _ = std::io::Read::read(&mut stream, &mut [0]);
                continue;
            }
            let body = if request.starts_with("GET /bad.ttl ") {
                "not turtle <"
            } else {
                "<urn:remote> a <http://www.w3.org/2002/07/owl#Class> ."
            };
            write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: text/turtle\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
        }
    });
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        test(&format!("http://{addr}"))
    }));
    drop(std::net::TcpStream::connect(addr).unwrap());
    let count = service.join().unwrap();
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
    count
}

fn live_fetch() -> (OntologyRequest, QueryOptions) {
    let mut opts = QueryOptions::default();
    opts.outbound.allow_private = true;
    (
        OntologyRequest {
            imports: ImportMode::Fetch,
            ..Default::default()
        },
        opts,
    )
}

#[test]
fn native_fetch_refuses_non_primary_roles_before_contact() {
    use crate::replication::{PrimaryRef, Role};
    for role in [
        Role::Replica {
            primary: PrimaryRef {
                url: "http://example.org".into(),
                dataset: "d".into(),
            },
        },
        Role::Demoted,
    ] {
        let mut refused = false;
        let contacts = with_import_server(|url| {
            let ds = dataset(&format!(":o a owl:Ontology ; owl:imports <{url}/a.ttl> ."));
            let start = ds.snapshot().commit;
            ds.set_role(role.clone()).unwrap();
            let (req, opts) = live_fetch();
            refused = matches!(
                ds.ontology().open(&req, &opts),
                Err(Error::ReadReplica { .. } | Error::Demoted)
            );
            assert_eq!(ds.snapshot().commit, start);
        });
        assert_eq!(contacts, 0, "{role:?}");
        assert!(refused);
    }
}

#[test]
fn native_fetch_advances_the_expected_head_across_its_own_commits() {
    let contacts = with_import_server(|url| {
        let ds = dataset(&format!(
            ":o a owl:Ontology ; owl:imports <{url}/a.ttl>, <{url}/b.ttl> ."
        ));
        let start = ds.snapshot().commit;
        let (req, mut opts) = live_fetch();
        opts.write.precondition = Some(crate::guard::Precondition::new(move |s| {
            if s.commit == start {
                Ok(())
            } else {
                Err(Error::PreconditionFailed("wrong head".into()))
            }
        }));
        let o = ds.ontology().open(&req, &opts).unwrap();
        assert_eq!(o.snapshot.commit, start + 2);
        assert!(o.imports.iter().all(|i| i.graph.is_some()));
    });
    assert_eq!(contacts, 2);
}

#[test]
fn native_fetch_propagates_guard_refusals_even_from_plain_open() {
    struct Guard;
    impl crate::guard::CommitGuard for Guard {
        fn describe(&self) -> String {
            "refuse imports".into()
        }
        fn check(
            &self,
            _: &crate::guard::Candidate<'_>,
        ) -> Result<crate::guard::ValidationSummary> {
            Err(Error::invalid("guard refused import"))
        }
    }
    let contacts = with_import_server(|url| {
        let ds = dataset(&format!(":o a owl:Ontology ; owl:imports <{url}/a.ttl> ."));
        let start = ds.snapshot().commit;
        ds.store().set_guard(Some(Arc::new(Guard)));
        let (req, opts) = live_fetch();
        assert!(
            matches!(ds.ontology().open(&req,&opts),Err(Error::Invalid(msg)) if msg=="guard refused import")
        );
        assert_eq!(ds.snapshot().commit, start);
    });
    assert_eq!(contacts, 1);
}

#[test]
fn native_fetch_validates_selectors_before_contact() {
    use serde_json::json;
    let contacts = with_import_server(|url| {
        let ds = dataset(&format!(":o a owl:Ontology ; owl:imports <{url}/a.ttl> ."));
        let start = ds.snapshot().commit;
        let (req, opts) = live_fetch();
        let handle = ds.ontology();
        for (op, mut args) in [
            ("individuals", json!({"type":"urn:T","untyped":true})),
            ("individuals", json!({"type":""})),
            ("hierarchy", json!({"inferences":true})),
            ("term", json!({"iri":"urn:t","sourceId":"bad"})),
            ("entity", json!({"kind":"unknown","iri":"urn:t"})),
            ("entities", json!({"limit":0})),
            ("axioms", json!({"type":"unknown"})),
            ("search", json!({"q":"x","offset":10000,"limit":100})),
            ("check", json!({"profiles":["unknown"]})),
            ("summary", json!({"view":"head","metrics":true})),
        ] {
            args["imports"] = json!("fetch");
            assert!(wire::call(&ds, op, &args, &opts).is_err(), "{op}");
            assert_eq!(ds.snapshot().commit, start, "{op}");
        }
        let q = browse::IndividualsRequest {
            class: Some("urn:C".into()),
            untyped: true,
            ..Default::default()
        };
        assert!(handle.individuals(&req, &q, &opts).is_err());
        let h = browse::HierarchyRequest {
            limit: 0,
            ..Default::default()
        };
        assert!(handle.hierarchy(&req, &h, &opts).is_err());
        let mut t = browse::TermRequest::new("urn:x");
        t.incoming = usize::MAX;
        assert!(handle.term(&req, &t, &opts).is_err());
        assert_eq!(ds.snapshot().commit, start);
    });
    assert_eq!(contacts, 0);
}

#[test]
fn native_fetch_warns_only_for_document_failures() {
    let contacts = with_import_server(|url| {
        let ds = dataset(&format!(
            ":o a owl:Ontology ; owl:imports <{url}/bad.ttl>, <{url}/good.ttl> ."
        ));
        let start = ds.snapshot().commit;
        let (_, opts) = live_fetch();
        let answer = wire::call(
            &ds,
            "summary",
            &serde_json::json!({"imports":"fetch"}),
            &opts,
        )
        .unwrap();
        assert_eq!(
            answer["fetchedImports"],
            serde_json::json!([format!("{url}/good.ttl")])
        );
        assert_eq!(answer["fetchWarnings"].as_array().unwrap().len(), 1);
        assert_eq!(ds.snapshot().commit, start + 1);
    });
    assert_eq!(contacts, 2);
}

#[test]
fn native_fetch_warns_on_one_document_timeout_and_continues() {
    for stage in ["headers", "body"] {
        let contacts = with_import_server(|url| {
            let slow = format!("{url}/stall-{stage}.ttl");
            let good = format!("{url}/valid.ttl");
            let ds = dataset(&format!(
                ":o a owl:Ontology ; owl:imports <{slow}>, <{good}> ."
            ));
            let start = ds.snapshot().commit;
            let (_, mut opts) = live_fetch();
            opts.outbound.timeout = std::time::Duration::from_millis(250);
            opts.outbound.request_timeout = std::time::Duration::from_secs(20);
            let answer = wire::call(
                &ds,
                "summary",
                &serde_json::json!({"imports":"fetch"}),
                &opts,
            )
            .unwrap();
            assert_eq!(answer["fetchedImports"], serde_json::json!([good]));
            let warnings = answer["fetchWarnings"].as_array().unwrap();
            assert_eq!(warnings.len(), 1);
            assert!(warnings[0].as_str().unwrap().contains(&slow));
            assert_eq!(ds.snapshot().commit, start + 1);
        });
        assert_eq!(contacts, 2);
    }
}

#[test]
fn native_fetch_fails_on_aggregate_timeout_or_caller_deadline() {
    use std::time::Duration;
    for stage in ["headers", "body"] {
        for caller in [false, true] {
            let contacts = with_import_server(|url| {
                let ds = dataset(&format!(
                    ":o a owl:Ontology ; owl:imports <{url}/stall-{stage}.ttl> ."
                ));
                let start = ds.snapshot().commit;
                let (req, mut opts) = live_fetch();
                opts.outbound.timeout = Duration::from_secs(20);
                let short = Duration::from_millis(250);
                if caller {
                    opts.timeout = Some(short);
                } else {
                    opts.outbound.request_timeout = short;
                }
                let error = ds
                    .ontology()
                    .open(&req, &opts)
                    .err()
                    .expect("the read must fail");
                if caller {
                    assert!(matches!(error, Error::Timeout), "{error:?}");
                } else {
                    assert!(error.to_string().contains("outbound requests"), "{error:?}");
                }
                assert_eq!(ds.snapshot().commit, start);
            });
            assert_eq!(contacts, 1);
        }
    }
}

#[test]
fn native_fetch_preserves_cancellation_and_shared_byte_limits() {
    use std::sync::atomic::{AtomicBool, Ordering};
    for cancel in [false, true] {
        let flag = Arc::new(AtomicBool::new(false));
        let signal = flag.clone();
        let contacts = serve_imports(
            move |_| signal.store(cancel, Ordering::Release),
            |url| {
                let ds = dataset(&format!(":o a owl:Ontology ; owl:imports <{url}/a.ttl> ."));
                let start = ds.snapshot().commit;
                let (req, mut opts) = live_fetch();
                opts.cancel = Some(flag);
                if !cancel {
                    opts.outbound.max_request_bytes = 1;
                }
                let error = ds
                    .ontology()
                    .open(&req, &opts)
                    .err()
                    .expect("the read must fail");
                if cancel {
                    assert!(matches!(error, Error::Cancelled), "{error:?}");
                } else {
                    assert!(matches!(error, Error::BudgetExceeded(_)), "{error:?}");
                }
                assert_eq!(ds.snapshot().commit, start);
            },
        );
        assert_eq!(contacts, 1);
    }
}

#[test]
fn native_fetch_refuses_a_competing_writer_during_the_second_download() {
    let ds = Dataset::memory();
    let writer = ds.clone();
    let contacts = serve_imports(
        move |n| {
            if n == 2 {
                writer
                    .update("INSERT DATA { <urn:other> <urn:p> 1 }")
                    .unwrap();
            }
        },
        |url| {
            ds.update(&format!("{PREFIXES} INSERT DATA {{ :o a owl:Ontology ; owl:imports <{url}/a.ttl>, <{url}/b.ttl> . }}")).unwrap();
            let start = ds.snapshot().commit;
            let (req, mut opts) = live_fetch();
            opts.write.precondition = Some(crate::guard::Precondition::new(move |s| {
                if s.commit == start {
                    Ok(())
                } else {
                    Err(Error::PreconditionFailed("wrong head".into()))
                }
            }));
            assert!(matches!(
                ds.ontology().open(&req, &opts),
                Err(Error::PreconditionFailed(_))
            ));
            assert_eq!(ds.snapshot().commit, start + 2);
            let opened = ds
                .ontology()
                .open(&Default::default(), &Default::default())
                .unwrap();
            assert_eq!(
                opened.imports.iter().filter(|i| i.graph.is_some()).count(),
                1
            );
        },
    );
    assert_eq!(contacts, 2);
}

#[test]
fn diffs_across_branches_require_both_policies_even_for_a_one_sided_import() {
    let (_dir, ds) = on_disk("GRAPH :pub { :o a owl:Ontology }");
    ds.create_branch("draft", &Default::default()).unwrap();
    let draft = ds.branch("draft").unwrap();
    draft
        .update(&format!(
            "{PREFIXES} INSERT DATA {{
        GRAPH :pub {{ :o owl:imports :secret }}
        GRAPH :secret {{ :Private a owl:Class }}
    }}"
        ))
        .unwrap();
    let req = OntologyRequest {
        graphs: vec![GraphRef::Named(ex("pub"))],
        imports: ImportMode::Dataset,
        ..Default::default()
    };
    let limited = QueryOptions {
        graphs: Some(only(&[&ex("pub")])),
        ..Default::default()
    };
    let all = QueryOptions::default();
    let main = ds.ontology();
    let other = draft.ontology();
    for (left, right, a, b) in [
        (&main, &other, &limited, &all),
        (&other, &main, &all, &limited),
    ] {
        assert!(matches!(
            right.diff_from(&req, (left, &At::Head, a), &At::Head, false, b),
            Err(crate::Error::NotFound(_))
        ));
    }
    let d = other
        .diff_from(&req, (&main, &At::Head, &all), &At::Head, false, &all)
        .unwrap();
    assert!(rendered(&d.added).iter().any(|a| a.contains("Private")));
    let (_dir2, unrelated) = on_disk("");
    assert!(
        other
            .diff_from(
                &req,
                (&unrelated.ontology(), &At::Head, &all),
                &At::Head,
                false,
                &all
            )
            .is_err()
    );
}

#[test]
fn diffs_across_branches_admit_only_the_selected_graphs() {
    let (_dir, ds) = on_disk("GRAPH :first { :A a owl:Class } GRAPH :second { :B a owl:Class }");
    ds.create_branch("draft", &Default::default()).unwrap();
    let draft = ds.branch("draft").unwrap();
    let unrelated: String = (0..5000).map(|i| format!(":s{i} :p :o . ")).collect();
    ds.update(&format!(
        "{PREFIXES} INSERT DATA {{ GRAPH :hidden {{ {unrelated} }} }}"
    ))
    .unwrap();
    draft
        .update(&format!(
            "{PREFIXES} INSERT DATA {{ GRAPH :second {{ :Added a owl:Class }} }}"
        ))
        .unwrap();
    let req = OntologyRequest {
        graphs: vec![GraphRef::Named(ex("first")), GraphRef::Named(ex("second"))],
        ..Default::default()
    };
    for graphs in [None, Some(only(&[&ex("first"), &ex("second")]))] {
        let opts = QueryOptions {
            graphs,
            max_memory_bytes: Some(512 * 1024),
            ..Default::default()
        };
        let diff = draft
            .ontology()
            .diff_from(
                &req,
                (&ds.ontology(), &At::Head, &opts),
                &At::Head,
                false,
                &opts,
            )
            .unwrap();
        assert!(rendered(&diff.added).iter().any(|a| a.contains("Added")));
        assert!(diff.removed.is_empty());
    }
}

#[test]
fn open_holds_decoded_terms_without_accumulating_vocabulary_scratch() {
    let mut body = String::new();
    for i in 0..2048 {
        body.push_str(&format!(
            ":C{i} a owl:Class ; rdfs:label \"Class {i}\" ; rdfs:comment \"{}\" .\n",
            "description ".repeat(16)
        ));
    }
    let ds = dataset(&body);
    let req = OntologyRequest::default();
    let mut options = opts();
    options.no_cache = true;
    let pool = crate::sparql::pool::QueryPool::new(12 << 20);
    let grant = Arc::new(pool.try_grant(0).unwrap());
    options.pool = Some(pool);
    options.grant = Some(grant.clone());
    options.max_memory_bytes = Some(1 << 20);
    assert!(matches!(ds.ontology().open(&req, &options),
        Err(Error::BudgetExceeded(b)) if b.kind == crate::BudgetKind::Memory));
    assert_eq!(grant.used(), 0);
    options.max_memory_bytes = None;
    let opened = ds.ontology().open(&req, &options).unwrap();
    assert_eq!(opened.ontology.len(), 3 * 2048);
    assert!(opened.ontology.unmapped.is_empty());
    assert!(grant.used() >= opened.ontology.retained_bytes() as u64);
    drop(opened);
    assert_eq!(grant.used(), 0);
}

#[test]
fn open_refuses_an_oversized_annotation_during_decode() {
    let ds = dataset(&format!(
        ":C a owl:Class ; rdfs:label \"{}\" .",
        "x".repeat(1 << 20)
    ));
    let mut options = opts();
    options.max_memory_bytes = Some(512 << 10);
    assert!(
        matches!(ds.ontology().open(&OntologyRequest::default(), &options),
        Err(Error::BudgetExceeded(b)) if b.kind == crate::BudgetKind::Memory)
    );
}

#[test]
fn admission_bounds_nested_triple_decode_before_allocating() {
    use crate::reasoning::memory::{Memory, term};
    let ds = Dataset::memory();
    let iri = oxrdf::NamedNode::new_unchecked("a:b");
    let mut value = Term::NamedNode(iri.clone());
    for _ in 0..32 {
        value = Term::Triple(Box::new(Triple::new(iri.clone(), iri.clone(), value)));
    }
    let mut tx = ds.store().write();
    let s = tx.intern(&Term::NamedNode(iri)).unwrap();
    let id = tx.intern(&value).unwrap();
    tx.insert([s, s, id, Id::DEFAULT_GRAPH]).unwrap();
    tx.commit().unwrap();
    let snap = ds.store().snapshot();
    let key = crate::id::term_key(&value);
    let peak = crate::id::key_decode_bytes(&key).unwrap();
    let mut tight = Memory::new(Some(peak - 1), None);
    assert!(matches!(term(&snap, id, &mut tight, &mut || Ok(())),
        Err(Error::BudgetExceeded(b)) if b.kind == crate::BudgetKind::Memory && b.requested >= peak));
    let mut ample = Memory::new(None, None);
    assert_eq!(
        term(&snap, id, &mut ample, &mut || Ok(())).unwrap(),
        Some(value)
    );
    assert!(ample.bytes() >= peak);
}

#[cfg(unix)]
#[test]
fn a_plain_assertion_that_cannot_be_read_is_an_error() {
    use crate::damaged_tests::{EVERY, damaged};
    let data = "@prefix owl: <http://www.w3.org/2002/07/owl#> .
        <http://ex.org/A> a owl:Class .
        <http://ex.org/a> a owl:NamedIndividual, <http://ex.org/A> .";
    let plain = Axiom::from(AxiomKind::ClassAssertion(
        class("A"),
        Individual::named(ex("a")),
    ));
    let held = |indexes: &[&str]| {
        let (_dir, root) = damaged(data, &[]);
        let o = Dataset::open(root)
            .unwrap()
            .ontology()
            .open(&OntologyRequest::default(), &opts())
            .unwrap();
        let (_dir, root) = damaged(data, indexes);
        let ds = Dataset::open(root).unwrap();
        holds_main(&ds.store().snapshot(), &o, &plain)
    };
    assert!(held(&[]).unwrap());
    assert!(held(&EVERY).is_err());
}

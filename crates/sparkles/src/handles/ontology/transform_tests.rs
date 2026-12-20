use super::*;

const ONTO: &str = r#"Prefix(:=<http://ex.org/>)
Prefix(rdfs:=<http://www.w3.org/2000/01/rdf-schema#>)
Ontology(<http://ex.org/o>
Declaration(Class(:A))
Declaration(Class(:B))
Declaration(Class(:C))
Declaration(Class(:D))
Declaration(ObjectProperty(:p))
AnnotationAssertion(rdfs:label :A "a"@en)
SubClassOf(:A :B)
SubClassOf(:B :C)
SubClassOf(:A :C)
SubClassOf(Annotation(rdfs:comment "why") :A ObjectSomeValuesFrom(:p :D))
EquivalentClasses(:D ObjectIntersectionOf(:C ObjectSomeValuesFrom(:p :B)))
)
"#;

fn read(path: &Path) -> WorkingOntology {
    WorkingOntology::read(
        path,
        &OntologyRequest::default(),
        1,
        &QueryOptions::default(),
    )
    .unwrap()
}

/// Each writer's output reads back as the same axioms, and the functional-style
/// writer writes the document the renderer writes.
#[test]
fn writers_round_trip() {
    let d = tempfile::tempdir().unwrap();
    let input = d.path().join("o.ofn");
    std::fs::write(&input, ONTO).unwrap();
    let mut w = read(&input);
    let c = ClassifyRequest::default();
    w.reason(&ReasonOptions::default(), &c, &QueryOptions::default())
        .unwrap();
    assert!(!w.doc.axioms.contains(&Axiom::sub_class_of(
        sparkles_owl::Class::new("http://ex.org/A"),
        sparkles_owl::Class::new("http://ex.org/C"),
    )));
    let ofn = d.path().join("r.ofn");
    w.write(&ofn).unwrap();
    assert_eq!(
        std::fs::read_to_string(&ofn).unwrap(),
        sparkles_owl::ofn::document(&w.renderer(), &w.doc.header, w.doc.axioms.iter())
    );
    for name in ["r.ofn", "r.owl", "r.ttl", "r.nt", "r.ofn.gz", "r.ttl.gz"] {
        let p = d.path().join(name);
        w.write(&p).unwrap();
        let back = read(&p);
        assert_eq!(back.doc, w.doc, "{name}");
    }
    assert_eq!(
        OutputFormat::of(Path::new("x.owx")).unwrap(),
        (OutputFormat::OwlXml, false)
    );
    assert_eq!(
        OutputFormat::of(Path::new("x.omn")).unwrap(),
        (OutputFormat::Manchester, false)
    );
    assert_eq!(
        OutputFormat::of(Path::new("x.obo")).unwrap(),
        (OutputFormat::Obo, false)
    );
    assert_eq!(
        OutputFormat::of(Path::new("x.json")).unwrap(),
        (OutputFormat::OboGraphsJson, false)
    );
    assert_eq!(
        OutputFormat::of(Path::new("x.owx.gz")).unwrap(),
        (OutputFormat::OwlXml, true)
    );
    assert!(OutputFormat::of(Path::new("x")).is_err());
    // OWL/XML and Manchester round-trip losslessly on the reasoned ontology
    let owx_path = d.path().join("r.owx");
    w.write(&owx_path).unwrap();
    let owx_doc = sparkles_owl::owx::parse(&std::fs::read_to_string(&owx_path).unwrap()).unwrap();
    assert_eq!(
        Document::new(owx_doc.header, owx_doc.axioms),
        w.doc,
        "r.owx"
    );
    let omn_path = d.path().join("r.omn");
    let omn_rep = w.write_reported(&omn_path).unwrap();
    assert!(omn_rep.is_lossless(), "{omn_rep:?}");
    let omn_doc =
        sparkles_owl::manchester::parse_document(&std::fs::read_to_string(&omn_path).unwrap())
            .unwrap();
    assert_eq!(
        Document::new(omn_doc.header, omn_doc.axioms),
        w.doc,
        "r.omn"
    );
    // OBO 1.4 and OBO Graphs JSON write cleanly and parse back
    let obo_path = d.path().join("r.obo");
    let _ = w.write_reported(&obo_path).unwrap();
    let obo_doc = sparkles_owl::obo::parse(&std::fs::read_to_string(&obo_path).unwrap()).unwrap();
    assert!(obo_doc.axioms.contains(&Axiom::sub_class_of(
        sparkles_owl::Class::new("http://ex.org/A"),
        sparkles_owl::Class::new("http://ex.org/B"),
    )));
    let json_path = d.path().join("r.json");
    let _ = w.write_reported(&json_path).unwrap();
    let json_doc =
        sparkles_owl::obographs::parse(&std::fs::read_to_string(&json_path).unwrap()).unwrap();
    assert!(json_doc.axioms.contains(&Axiom::sub_class_of(
        sparkles_owl::Class::new("http://ex.org/A"),
        sparkles_owl::Class::new("http://ex.org/B"),
    )));
    // a file of the document classifies as the document
    let file = w.to_file().unwrap();
    let out = file.classify(&c, &QueryOptions::default()).unwrap();
    assert!(out.classification.consistent);
    assert!(out.classification.taxonomy.is_subclass(
        &sparkles_owl::Class::new("http://ex.org/A"),
        &sparkles_owl::Class::new("http://ex.org/C"),
    ));
}
/// A triple that maps to no axiom, here the domain of a property that is not
/// declared, is left out of every classification of the ontology: a strict reason
/// refuses, and one that is not strict answers incomplete.
#[test]
fn a_triple_that_maps_to_no_axiom_is_left_out() {
    let d = tempfile::tempdir().unwrap();
    let input = d.path().join("o.ttl");
    std::fs::write(
        &input,
        "@prefix : <http://ex.org/> . @prefix owl: <http://www.w3.org/2002/07/owl#> .
             @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
             :A a owl:Class . :B a owl:Class . :C a owl:Class .
             :p rdfs:domain :A . :A owl:disjointWith :B . :C rdfs:subClassOf :B .
             :x :p :y . :x a :B .",
    )
    .unwrap();
    let mut w = read(&input);
    assert!(w.unmapped.count > 0, "the domain triple maps to an axiom");
    assert!(
        w.unmapped.triples.iter().any(|t| t.to_string()
            == "<http://ex.org/p> <http://www.w3.org/2000/01/rdf-schema#domain> <http://ex.org/A>"),
        "{:?}",
        w.unmapped
    );
    let strict = ClassifyRequest {
        strict: true,
        ..Default::default()
    };
    let err = w
        .reason(&ReasonOptions::default(), &strict, &QueryOptions::default())
        .unwrap_err();
    assert!(format!("{err:?}").contains("map to no axiom"), "{err:?}");
}

/// A file of the working ontology, as a chained command classifies it, counts the
/// input's triples that map to no axiom, which the document has lost: here an
/// undeclared property's domain and a class assertion of a blank node that no triple
/// describes. Its classification answers incomplete after a reason that is not
/// strict, and a strict one refuses.
#[test]
fn a_file_of_the_working_ontology_counts_the_unmapped_triples() {
    let d = tempfile::tempdir().unwrap();
    let input = d.path().join("o.ttl");
    std::fs::write(
        &input,
        "@prefix : <http://ex.org/> . @prefix owl: <http://www.w3.org/2002/07/owl#> .
             @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
             :A a owl:Class . :B a owl:Class . :B rdfs:subClassOf :A .
             :p rdfs:domain :A . :x a _:missing .",
    )
    .unwrap();
    let mut w = read(&input);
    assert_eq!(w.unmapped.count, 2, "{:?}", w.unmapped);
    assert!(
        w.unmapped
            .triples
            .iter()
            .any(|t| t.predicate.as_str() == sparkles_owl::vocab::RDF_TYPE
                && matches!(t.object, oxrdf::Term::BlankNode(_))),
        "{:?}",
        w.unmapped
    );
    w.reason(
        &ReasonOptions::default(),
        &ClassifyRequest::default(),
        &QueryOptions::default(),
    )
    .unwrap();
    let file = w.to_file().unwrap();
    for assertions in [false, true] {
        let reports = file
            .check(
                &super::super::CheckRequest {
                    assertions,
                    max_violations: 1,
                    ..Default::default()
                },
                &QueryOptions::default(),
            )
            .unwrap();
        assert!(!reports[0].conforms);
        assert_eq!(reports[0].total, 2);
        assert!(reports[0].truncated);
        let c = ClassifyRequest {
            assertions,
            ..Default::default()
        };
        let out = file.classify(&c, &QueryOptions::default()).unwrap();
        let k = &out.classification;
        assert!(!k.complete, "assertions {assertions}");
        assert_eq!(k.unmapped, w.unmapped, "assertions {assertions}");
        let strict = ClassifyRequest { strict: true, ..c };
        let Err(err) = file.classify(&strict, &QueryOptions::default()) else {
            panic!("assertions {assertions}: a strict run answered");
        };
        assert!(err.to_string().contains("map to no axiom"), "{err}");
    }
    // the document a file of the working ontology hands on keeps them too
    let (_, unmapped) = file
        .into_counted_document(&QueryOptions::default())
        .unwrap();
    assert_eq!(unmapped, w.unmapped);
}

/// Checks that a classification of the Turtle file `ttl` and of the functional-style
/// file `ofn`, each read directly and as the working ontology after `reason` and after
/// `materialize`, lists `statement` as the one triple that maps to no axiom, with the
/// assertions and without them, and that a strict one refuses, while the document of
/// each transformation still holds the statement (`kept`).
fn chained_swrl_statement(ttl: &str, ofn: &str, statement: &str, kept: &dyn Fn(&Document) -> bool) {
    let d = tempfile::tempdir().unwrap();
    let ttl_path = d.path().join("o.ttl");
    std::fs::write(&ttl_path, ttl).unwrap();
    let ofn_path = d.path().join("o.ofn");
    std::fs::write(&ofn_path, ofn).unwrap();
    let opts = QueryOptions::default();
    let incomplete = |file: &OntologyFile, what: &str| {
        for assertions in [false, true] {
            let c = ClassifyRequest {
                assertions,
                ..Default::default()
            };
            let what = format!("{what}, assertions {assertions}");
            let out = file.classify(&c, &opts).unwrap();
            let k = &out.classification;
            assert!(!k.complete, "{what}");
            assert_eq!(k.unmapped.count, 1, "{what}: {:?}", k.unmapped);
            assert_eq!(k.unmapped.triples.len(), 1, "{what}: {:?}", k.unmapped);
            assert_eq!(k.unmapped.triples[0].to_string(), statement, "{what}");
            let strict = ClassifyRequest { strict: true, ..c };
            let Err(err) = file.classify(&strict, &opts) else {
                panic!("{what}: a strict run answered");
            };
            assert!(err.to_string().contains("map to no axiom"), "{what}: {err}");
        }
    };
    for input in [&ttl_path, &ofn_path] {
        let name = input.display().to_string();
        let file = OntologyFile::read(input, &OntologyRequest::default(), 1)
            .unwrap()
            .expect("the file reads directly");
        incomplete(&file, &name);
        for step in ["reason", "materialize"] {
            let mut w = read(input);
            assert_eq!(w.unmapped.count, 0, "{name}: {:?}", w.unmapped);
            let c = ClassifyRequest::default();
            match step {
                "reason" => w.reason(&ReasonOptions::default(), &c, &opts).map(drop),
                _ => w
                    .materialize(&MaterializeOptions::default(), &c, &opts)
                    .map(drop),
            }
            .unwrap();
            assert!(kept(&w.doc), "{name} {step}: {:?}", w.doc);
            let file = w.to_file().unwrap();
            incomplete(&file, &format!("{name} after {step}"));
            // the document the file hands on still holds the statement
            let (doc, _) = file.into_counted_document(&opts).unwrap();
            assert!(kept(&doc), "{name} {step}: {:?}", doc);
        }
    }
}

const SWRL_BODY: &str = "http://www.w3.org/2003/11/swrl#body";

/// A predicate in the SWRL namespace that the ontology declares an annotation property
/// is read with the terminology, so the document of a chained command holds its
/// statement as an annotation assertion, which a classification drops as having no
/// logical content. A classification of the working ontology after `reason` or
/// `materialize` still counts the statement's triple as unmapped, with the assertions
/// and without them, and a strict one refuses, as a classification of the file read
/// directly does, from Turtle and from functional-style syntax.
#[test]
fn a_chained_classification_counts_a_swrl_statement_that_the_terminology_read() {
    chained_swrl_statement(
        "@prefix : <http://ex.org/> . @prefix owl: <http://www.w3.org/2002/07/owl#> .
             @prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .
             @prefix swrl: <http://www.w3.org/2003/11/swrl#> .
             :A a owl:Class . swrl:body a owl:AnnotationProperty . :rule swrl:body rdf:nil .",
        "Prefix(:=<http://ex.org/>)
Prefix(rdf:=<http://www.w3.org/1999/02/22-rdf-syntax-ns#>)
Prefix(swrl:=<http://www.w3.org/2003/11/swrl#>)
Ontology(<http://ex.org/o>
Declaration(Class(:A))
Declaration(AnnotationProperty(swrl:body))
AnnotationAssertion(swrl:body :rule rdf:nil)
)
",
        &format!(
            "<http://ex.org/rule> <{SWRL_BODY}> <http://www.w3.org/1999/02/22-rdf-syntax-ns#nil>"
        ),
        &|doc| {
            doc.axioms.iter().any(|a| {
                    matches!(&a.kind, AxiomKind::AnnotationAssertion(p, _, _) if p.as_str() == SWRL_BODY)
                })
        },
    );
}

/// An annotation of the ontology by a SWRL predicate is a statement on the ontology's
/// node, which the header holds and no axiom does. A classification counts its triple
/// as unmapped and a strict one refuses, read directly and as the working ontology
/// after `reason` or `materialize`, whose header keeps the annotation.
#[test]
fn a_chained_classification_counts_a_swrl_annotation_of_the_ontology() {
    chained_swrl_statement(
        "@prefix : <http://ex.org/> . @prefix owl: <http://www.w3.org/2002/07/owl#> .
             @prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .
             @prefix swrl: <http://www.w3.org/2003/11/swrl#> .
             :o a owl:Ontology . :o swrl:body rdf:nil .
             :A a owl:Class . swrl:body a owl:AnnotationProperty .",
        "Prefix(:=<http://ex.org/>)
Prefix(rdf:=<http://www.w3.org/1999/02/22-rdf-syntax-ns#>)
Prefix(swrl:=<http://www.w3.org/2003/11/swrl#>)
Ontology(<http://ex.org/o>
Annotation(swrl:body rdf:nil)
Declaration(Class(:A))
Declaration(AnnotationProperty(swrl:body))
)
",
        &format!(
            "<http://ex.org/o> <{SWRL_BODY}> <http://www.w3.org/1999/02/22-rdf-syntax-ns#nil>"
        ),
        &|doc| {
            doc.header
                .annotations
                .iter()
                .any(|a| a.property.as_str() == SWRL_BODY)
        },
    );
}

/// The rule triples that a search of an ontology read from axioms counts from the terms
/// of its header and axioms are those that the writer writes for them, as a set, here
/// for a nested annotation of the ontology, an assertion of an inverse property, an
/// annotated SWRL class assertion, an annotated equivalence of three whose sibling
/// annotations differ only in their nesting, a data property assertion, an anonymous
/// annotation value and source blank node subject, and one triple that two annotated
/// axioms write.
#[test]
fn the_rule_triples_counted_from_axioms_are_those_the_writer_writes() {
    let d = tempfile::tempdir().unwrap();
    let input = d.path().join("o.ofn");
    std::fs::write(
        &input,
        "Prefix(:=<http://ex.org/>)
Prefix(rdf:=<http://www.w3.org/1999/02/22-rdf-syntax-ns#>)
Prefix(rdfs:=<http://www.w3.org/2000/01/rdf-schema#>)
Prefix(swrl:=<http://www.w3.org/2003/11/swrl#>)
Ontology(<http://ex.org/o>
Annotation(Annotation(swrl:head \"inner\") swrl:body rdf:nil)
Declaration(Class(:A))
Declaration(Class(:B))
Declaration(Class(:C))
Declaration(Class(swrl:Imp))
Declaration(ObjectProperty(swrl:argument1))
Declaration(DataProperty(swrl:argument2))
Declaration(AnnotationProperty(rdf:type))
Declaration(AnnotationProperty(swrl:body))
Declaration(AnnotationProperty(swrl:head))
ObjectPropertyAssertion(Annotation(rdfs:label \"i\") ObjectInverseOf(swrl:argument1) :x :y)
ClassAssertion(Annotation(swrl:body _:rule1) Annotation(swrl:head \"second\") swrl:Imp :r)
EquivalentClasses(
  Annotation(Annotation(rdfs:label \"one\") rdf:type swrl:Imp)
  Annotation(Annotation(rdfs:label \"two\") rdf:type swrl:Imp)
  Annotation(Annotation(swrl:head \"nested-a\") swrl:body \"e\")
  Annotation(Annotation(swrl:head \"nested-b\") swrl:body \"e\")
  :A :B :C)
DataPropertyAssertion(Annotation(rdfs:label \"d\") swrl:argument2 :x \"v\")
AnnotationAssertion(Annotation(rdfs:label \"one\") swrl:body :rule rdf:nil)
AnnotationAssertion(Annotation(rdfs:label \"two\") swrl:body :rule rdf:nil)
AnnotationAssertion(swrl:body _:rule2 _:rule1)
)
",
    )
    .unwrap();
    let file = read(&input).to_file().unwrap();
    let o = &file.ontology;
    assert!(o.triples.is_empty());
    assert!(o.axioms.keys().any(|a| matches!(
        &a.kind,
        AxiomKind::EquivalentClasses(cs) if cs.len() == 3
    )));
    let written: std::collections::HashSet<oxrdf::Triple> = sparkles_owl::write::ontology_triples(
        &o.header,
        o.axioms.keys(),
        &mut sparkles_owl::write::counter("written"),
    )
    .into_iter()
    .filter(super::super::classify::rule_triple)
    .collect();
    let opts = QueryOptions::default();
    let work = super::super::classify::file_working(&opts);
    let found = super::super::classify::file_rule_triples(o, &opts, &work).unwrap();
    // 2 of the header, 1 inverse, 3 of the class assertion, 8 of the equivalence's
    // two pairs (each pair: 1 rdf:type swrl:Imp + 1 swrl:body "e" on the axiom node
    // + 2 nested swrl:head on distinct annotation nodes), 1 data, 1 shared named,
    // and 1 source blank-node assertion
    assert_eq!(written.len(), 17, "{written:#?}");
    assert_eq!(found.count, written.len(), "{:#?}", found.triples);
    assert_eq!(found.triples.len(), written.len());
    let source_blanks: std::collections::BTreeSet<&str> = ["rule1", "rule2"].into();
    let is_source_subject = |s: &oxrdf::NamedOrBlankNode| match s {
        oxrdf::NamedOrBlankNode::NamedNode(_) => true,
        oxrdf::NamedOrBlankNode::BlankNode(b) => source_blanks.contains(b.as_str()),
    };
    // the triples of nodes the ontology names (IRIs and source blank nodes) agree
    // verbatim across both subject and object positions
    let source_triples = |ts: &mut dyn Iterator<Item = &oxrdf::Triple>| -> Vec<String> {
        let mut v: Vec<String> = ts
            .filter(|t| is_source_subject(&t.subject))
            .map(|t| t.to_string())
            .collect();
        v.sort();
        v
    };
    assert_eq!(
        source_triples(&mut found.triples.iter()),
        source_triples(&mut written.iter())
    );
    // the triples of each generated blank node agree up to node label bijection, and
    // no generated blank-node subject aliases any source blank node in subject or
    // object position
    let generated_groups = |ts: &mut dyn Iterator<Item = &oxrdf::Triple>| -> Vec<Vec<String>> {
        let mut by: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for t in ts {
            if !is_source_subject(&t.subject)
                && let oxrdf::NamedOrBlankNode::BlankNode(b) = &t.subject
            {
                assert!(
                    !source_blanks.contains(b.as_str()),
                    "generated subject aliased source blank node: {t}"
                );
                if let oxrdf::Term::BlankNode(obj) = &t.object {
                    assert_ne!(b, obj, "false self-loop on generated blank node: {t}");
                }
                by.entry(b.as_str().to_string())
                    .or_default()
                    .push(format!("{} {}", t.predicate, t.object));
            }
        }
        let mut v: Vec<Vec<String>> = by
            .into_values()
            .map(|mut g| {
                g.sort();
                g
            })
            .collect();
        v.sort();
        v
    };
    let blank = generated_groups(&mut written.iter());
    assert!(blank.iter().any(|g| g.len() == 2), "{blank:?}");
    assert_eq!(generated_groups(&mut found.triples.iter()), blank);
}

/// Sibling annotations on a generated blank node that share a property and value and
/// differ only in their nested annotations write one main triple to the RDF graph
/// while each nested set keeps its own annotation node. Both `file_rule_triples` and
/// a chained classification count the main triple once per generated subject.
#[test]
fn sibling_annotations_with_distinct_nesting_count_once_per_generated_subject() {
    let d = tempfile::tempdir().unwrap();
    let input = d.path().join("o.ofn");
    std::fs::write(
        &input,
        "Prefix(:=<http://ex.org/>)
Prefix(rdf:=<http://www.w3.org/1999/02/22-rdf-syntax-ns#>)
Prefix(rdfs:=<http://www.w3.org/2000/01/rdf-schema#>)
Prefix(swrl:=<http://www.w3.org/2003/11/swrl#>)
Ontology(<http://ex.org/o>
  Declaration(AnnotationProperty(rdf:type))
  Declaration(Class(:A))
  Declaration(Class(:B))
  SubClassOf(
    Annotation(Annotation(rdfs:label \"one\") rdf:type swrl:Imp)
    Annotation(Annotation(rdfs:label \"two\") rdf:type swrl:Imp)
    :A :B)
)
",
    )
    .unwrap();
    let opts = QueryOptions::default();
    let file = read(&input).to_file().unwrap();
    let work = super::super::classify::file_working(&opts);
    let found = super::super::classify::file_rule_triples(&file.ontology, &opts, &work).unwrap();
    assert_eq!(found.count, 1, "{:#?}", found.triples);
    assert_eq!(found.triples.len(), 1, "{:#?}", found.triples);
    let k = file
        .classify(&ClassifyRequest::default(), &opts)
        .unwrap()
        .classification;
    assert!(!k.complete);
    assert_eq!(k.unmapped.count, 1, "{:#?}", k.unmapped.triples);
    assert_eq!(k.unmapped.triples.len(), 1, "{:#?}", k.unmapped.triples);

    // Same sibling duplication on a 3-class equivalence (2 adjacent pairs -> 2 triples).
    let eq_input = d.path().join("eq.ofn");
    std::fs::write(
        &eq_input,
        "Prefix(:=<http://ex.org/>)
Prefix(rdf:=<http://www.w3.org/1999/02/22-rdf-syntax-ns#>)
Prefix(rdfs:=<http://www.w3.org/2000/01/rdf-schema#>)
Prefix(swrl:=<http://www.w3.org/2003/11/swrl#>)
Ontology(<http://ex.org/o>
  Declaration(AnnotationProperty(rdf:type))
  Declaration(Class(:A))
  Declaration(Class(:B))
  Declaration(Class(:C))
  EquivalentClasses(
    Annotation(Annotation(rdfs:label \"one\") rdf:type swrl:Imp)
    Annotation(Annotation(rdfs:label \"two\") rdf:type swrl:Imp)
    :A :B :C)
)
",
    )
    .unwrap();
    let eq_file = read(&eq_input).to_file().unwrap();
    let eq_work = super::super::classify::file_working(&opts);
    let eq_found =
        super::super::classify::file_rule_triples(&eq_file.ontology, &opts, &eq_work).unwrap();
    assert_eq!(eq_found.count, 2, "{:#?}", eq_found.triples);
    assert_eq!(eq_found.triples.len(), 2, "{:#?}", eq_found.triples);
    assert_ne!(eq_found.triples[0].subject, eq_found.triples[1].subject);
}

/// Generated blank-node labels for reported rule triples avoid every source blank
/// node in the report (in both subject and object positions, including assertions
/// reported alongside terminology rule triples), preventing false self-loops and
/// accidental node aliasing.
#[test]
fn generated_rule_blank_nodes_avoid_input_blank_node_labels() {
    let d = tempfile::tempdir().unwrap();
    let input = d.path().join("anon.ofn");
    std::fs::write(
        &input,
        "Prefix(:=<http://ex.org/>)
Prefix(swrl:=<http://www.w3.org/2003/11/swrl#>)
Ontology(
  Declaration(AnnotationProperty(swrl:body))
  Declaration(Class(:A))
  Declaration(Class(:B))
  SubClassOf(Annotation(swrl:body _:rule2) :A :B)
)
",
    )
    .unwrap();
    let opts = QueryOptions::default();
    let file = read(&input).to_file().unwrap();
    let work = super::super::classify::file_working(&opts);
    let found = super::super::classify::file_rule_triples(&file.ontology, &opts, &work).unwrap();
    assert_eq!(found.count, 1, "{:#?}", found.triples);
    assert_eq!(found.triples.len(), 1);
    let t = &found.triples[0];
    assert_eq!(t.object, oxrdf::BlankNode::new_unchecked("rule2").into());
    assert_ne!(
        t.subject,
        oxrdf::BlankNode::new_unchecked("rule2").into(),
        "generated subject must not form a self-loop with source _:rule2: {t}"
    );

    // Colliding source blank nodes in both object and subject positions, including
    // a streamed assertion (`assertions: true` via unread, `assertions: false` via seen).
    let multi = d.path().join("multi.ofn");
    std::fs::write(
        &multi,
        "Prefix(:=<http://ex.org/>)
Prefix(swrl:=<http://www.w3.org/2003/11/swrl#>)
Ontology(
  Declaration(AnnotationProperty(swrl:body))
  Declaration(AnnotationProperty(swrl:head))
  Declaration(Class(:A))
  Declaration(Class(:B))
  SubClassOf(
    Annotation(swrl:body _:rule1)
    Annotation(swrl:head _:rule2)
    :A :B)
  AnnotationAssertion(swrl:body _:rule3 \"a\")
)
",
    )
    .unwrap();
    let multi_file = read(&multi).to_file().unwrap();
    for assertions in [false, true] {
        let k = multi_file
            .classify(
                &ClassifyRequest {
                    assertions,
                    ..Default::default()
                },
                &opts,
            )
            .unwrap()
            .classification;
        assert!(!k.complete, "assertions={assertions}");
        let mut gen_subjects = std::collections::BTreeSet::new();
        for t in &k.unmapped.triples {
            if t.object == oxrdf::BlankNode::new_unchecked("rule1").into()
                || t.object == oxrdf::BlankNode::new_unchecked("rule2").into()
            {
                let oxrdf::NamedOrBlankNode::BlankNode(b) = &t.subject else {
                    panic!("expected generated blank subject: {t}");
                };
                assert!(
                    !matches!(b.as_str(), "rule1" | "rule2" | "rule3"),
                    "assertions={assertions}: generated subject aliased source blank node: {t}"
                );
                gen_subjects.insert(b.as_str().to_string());
            }
        }
        // Both annotations on the single SubClassOf share one generated blank node.
        assert_eq!(
            gen_subjects.len(),
            1,
            "assertions={assertions}: {:#?}",
            k.unmapped.triples
        );
    }
}

/// Fresh-label assignment uses fixed stack scratch bounded by `UNMAPPED_LISTED`, so
/// both the initial file rule scan (with 100 colliding carried blank nodes and zero
/// remaining budget headroom beyond the single sampled rule copy) and late
/// `avoid_collision` relabeling assign non-colliding labels without allocating
/// unbudgeted scratch tables.
#[test]
fn fresh_rule_labels_avoid_hundred_carried_blanks_at_exact_copy_budget() {
    let d = tempfile::tempdir().unwrap();
    let input = d.path().join("single.ofn");
    std::fs::write(
        &input,
        "Prefix(:=<http://ex.org/>)
Prefix(swrl:=<http://www.w3.org/2003/11/swrl#>)
Ontology(<http://ex.org/o>
  Declaration(AnnotationProperty(swrl:body))
  Declaration(Class(:A))
  Declaration(Class(:B))
  SubClassOf(Annotation(swrl:body \"x\") :A :B)
)
",
    )
    .unwrap();
    let file = read(&input).to_file().unwrap();
    assert!(file.ontology.triples.is_empty());

    let pred = oxrdf::NamedNode::new_unchecked("http://ex.org/p");
    let val = oxrdf::Term::Literal(oxrdf::Literal::new_simple_literal("v"));
    let carried: Vec<oxrdf::Triple> = (1..=sparkles_owl::classify::UNMAPPED_LISTED)
        .map(|i| {
            oxrdf::Triple::new(
                oxrdf::BlankNode::new_unchecked(format!("rule{i}")),
                pred.clone(),
                val.clone(),
            )
        })
        .collect();

    // Measure the exact single-copy charge (zero remaining headroom for any heap
    // scratch table).
    let unbounded = QueryOptions::default();
    let probe_work = super::super::classify::file_working(&unbounded);
    let probe = super::super::classify::file_rule_triples_for_report(
        &file.ontology,
        &unbounded,
        &probe_work,
        &[&carried],
    )
    .unwrap();
    let exact_bytes = probe_work.lock().bytes();
    assert!(exact_bytes > 256 && exact_bytes < 512, "{exact_bytes}");
    assert_eq!(probe.unmapped.triples.len(), 1);
    assert_eq!(
        probe.unmapped.triples[0].subject,
        oxrdf::BlankNode::new_unchecked("rule101").into()
    );

    // One byte less than the copy charge refuses before making the copy.
    let short_opts = QueryOptions {
        max_memory_bytes: Some(exact_bytes - 1),
        ..QueryOptions::default()
    };
    let short_work = super::super::classify::file_working(&short_opts);
    super::super::classify::RULE_COPIES.with(|n| n.set(0));
    let refused = super::super::classify::file_rule_triples_for_report(
        &file.ontology,
        &short_opts,
        &short_work,
        &[&carried],
    );
    assert!(
        matches!(&refused, Err(Error::BudgetExceeded(b)) if b.kind == crate::BudgetKind::Memory),
        "{:?}",
        refused.err()
    );
    assert_eq!(super::super::classify::RULE_COPIES.with(|n| n.get()), 0);

    // Exact copy budget admits the copy and assigns `_:rule101` with zero headroom.
    let exact_opts = QueryOptions {
        max_memory_bytes: Some(exact_bytes),
        ..QueryOptions::default()
    };
    let exact_work = super::super::classify::file_working(&exact_opts);
    let rules = super::super::classify::file_rule_triples_for_report(
        &file.ontology,
        &exact_opts,
        &exact_work,
        &[&carried],
    )
    .unwrap();
    assert_eq!(exact_work.lock().bytes(), exact_bytes);
    assert_eq!(rules.unmapped.count, 1);
    assert_eq!(rules.unmapped.triples.len(), 1);
    assert_eq!(
        rules.unmapped.triples[0].subject,
        oxrdf::BlankNode::new_unchecked("rule101").into()
    );

    // Late assertion relabeling: keep `_:rule101` when `extra` does not collide, and
    // relabel to `_:rule102` when `extra` collides with `_:rule101` (with `_:rule100`
    // in `extra`'s object position and `_:rule1.._:rule99` in the report tail).
    let mut out = rules.unmapped.clone();
    for t in &carried[..sparkles_owl::classify::UNMAPPED_LISTED - 1] {
        out.push(t);
    }
    assert_eq!(out.triples.len(), sparkles_owl::classify::UNMAPPED_LISTED);
    let non_colliding = oxrdf::Triple::new(
        oxrdf::BlankNode::new_unchecked("other"),
        pred.clone(),
        val.clone(),
    );
    rules.avoid_collision(&mut out, Some(&non_colliding));
    assert_eq!(
        out.triples[0].subject,
        oxrdf::BlankNode::new_unchecked("rule101").into()
    );

    let colliding = oxrdf::Triple::new(
        oxrdf::BlankNode::new_unchecked("rule101"),
        pred,
        oxrdf::BlankNode::new_unchecked("rule100"),
    );
    rules.avoid_collision(&mut out, Some(&colliding));
    assert_eq!(
        out.triples[0].subject,
        oxrdf::BlankNode::new_unchecked("rule102").into()
    );
}

/// The working read takes a header annotation by `rdf:type` with a SWRL class as its
/// value, which the writer writes as a typing of the ontology's node by that class, a
/// triple of a SWRL rule. A classification of the working ontology after `reason` or
/// `materialize` counts it as unmapped, with the assertions and without them, and a
/// strict one refuses.
#[test]
fn a_chained_classification_counts_a_swrl_typing_of_the_ontology() {
    let d = tempfile::tempdir().unwrap();
    let input = d.path().join("o.ofn");
    std::fs::write(
        &input,
        "Prefix(:=<http://ex.org/>)
Prefix(rdf:=<http://www.w3.org/1999/02/22-rdf-syntax-ns#>)
Prefix(swrl:=<http://www.w3.org/2003/11/swrl#>)
Ontology(<http://ex.org/o>
Annotation(rdf:type swrl:Imp)
Declaration(AnnotationProperty(rdf:type))
Declaration(Class(:A))
)
",
    )
    .unwrap();
    let statement = "<http://ex.org/o> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://www.w3.org/2003/11/swrl#Imp>";
    let opts = QueryOptions::default();
    for step in ["reason", "materialize"] {
        let mut w = read(&input);
        let c = ClassifyRequest::default();
        match step {
            "reason" => w.reason(&ReasonOptions::default(), &c, &opts).map(drop),
            _ => w
                .materialize(&MaterializeOptions::default(), &c, &opts)
                .map(drop),
        }
        .unwrap();
        assert!(
            w.doc
                .header
                .annotations
                .iter()
                .any(|a| a.property.as_str() == sparkles_owl::vocab::RDF_TYPE),
            "{step}: {:?}",
            w.doc.header
        );
        let file = w.to_file().unwrap();
        for assertions in [false, true] {
            let what = format!("{step}, assertions {assertions}");
            let c = ClassifyRequest {
                assertions,
                ..Default::default()
            };
            let k = file.classify(&c, &opts).unwrap().classification;
            assert!(!k.complete, "{what}");
            assert_eq!(k.unmapped.count, 1, "{what}: {:?}", k.unmapped);
            assert_eq!(k.unmapped.triples.len(), 1, "{what}");
            assert_eq!(k.unmapped.triples[0].to_string(), statement, "{what}");
            let strict = ClassifyRequest { strict: true, ..c };
            let Err(err) = file.classify(&strict, &opts) else {
                panic!("{what}: a strict run answered");
            };
            assert!(err.to_string().contains("map to no axiom"), "{what}: {err}");
        }
    }
}

/// The table of the triples that the search of an ontology read from axioms has seen
/// is charged before it grows, with the old table still charged while the new one is
/// made. A budget that holds the grown table but not both at once refuses the search at
/// the growth, and one that holds both answers.
#[test]
fn the_table_of_seen_rule_triples_is_charged_as_it_grows() {
    use sparkles_budget::sizes::{table_bytes_for, table_grown};
    // the first growth of the table past 800 entries
    let (mut cap, mut len) = (0, 0);
    let (old, new) = loop {
        let grown = table_grown(cap, len, 1);
        if grown != cap && len >= 800 {
            break (cap, grown);
        }
        cap = grown;
        len += 1;
    };
    let n = old + 1;
    let mut ofn = String::from(
        "Prefix(:=<http://ex.org/>)
Prefix(rdf:=<http://www.w3.org/1999/02/22-rdf-syntax-ns#>)
Prefix(swrl:=<http://www.w3.org/2003/11/swrl#>)
Ontology(<http://ex.org/o>
Declaration(AnnotationProperty(swrl:body))
",
    );
    for i in 0..n {
        ofn.push_str(&format!("AnnotationAssertion(swrl:body :r{i} rdf:nil)\n"));
    }
    ofn.push_str(")\n");
    let d = tempfile::tempdir().unwrap();
    let input = d.path().join("o.ofn");
    std::fs::write(&input, ofn).unwrap();
    let file = read(&input).to_file().unwrap();
    let o = &file.ontology;
    assert!(o.triples.is_empty());
    let old_bytes = table_bytes_for::<oxrdf::TripleRef<'static>>(old) as u64;
    let new_bytes = table_bytes_for::<oxrdf::TripleRef<'static>>(new) as u64;
    // at most what the report's hundred copies of these short triples are charged
    let sample = 100 * (256 + 128);
    let slack = 4 << 10;
    assert!(old_bytes > sample + slack, "{old_bytes}");
    let search = |limit: u64| {
        let opts = QueryOptions {
            max_memory_bytes: Some(limit),
            ..QueryOptions::default()
        };
        let work = super::super::classify::file_working(&opts);
        super::super::classify::file_rule_triples(o, &opts, &work)
    };
    let out = search(new_bytes + sample + slack);
    assert!(
        matches!(&out, Err(Error::BudgetExceeded(b)) if b.kind == crate::BudgetKind::Memory),
        "{:?}",
        out.as_ref().map(|u| u.count)
    );
    let found = search(old_bytes + new_bytes + sample + slack).unwrap();
    assert_eq!(found.count, n);
    assert_eq!(found.triples.len(), 100);
}

/// A wide equivalence that the writer writes as one main triple for each pair of
/// neighbours, each annotated, is walked once when its annotations hold no rule triple,
/// and only as often as the report has room when they hold one, while the count is
/// that of every pair.
#[test]
fn a_wide_annotated_equivalence_is_walked_once_for_its_count() {
    const CLASSES: usize = 151;
    const LABELS: usize = 200;
    let opts = QueryOptions::default();
    for rule in [false, true] {
        let mut ofn = String::from(
            "Prefix(:=<http://ex.org/>)
Prefix(rdfs:=<http://www.w3.org/2000/01/rdf-schema#>)
Prefix(swrl:=<http://www.w3.org/2003/11/swrl#>)
Ontology(<http://ex.org/o>
EquivalentClasses(",
        );
        if rule {
            ofn.push_str("Annotation(swrl:body \"r\") ");
        }
        for i in 0..LABELS {
            ofn.push_str(&format!("Annotation(rdfs:label \"l{i}\") "));
        }
        for i in 0..CLASSES {
            ofn.push_str(&format!(":C{i} "));
        }
        ofn.push_str(")\n)\n");
        let d = tempfile::tempdir().unwrap();
        let input = d.path().join("o.ofn");
        std::fs::write(&input, ofn).unwrap();
        let file = read(&input).to_file().unwrap();
        let o = &file.ontology;
        // declarations, if the read adds any, carry no annotations
        let axioms = o.axioms.len();
        let work = super::super::classify::file_working(&opts);
        let found = super::super::classify::file_rule_triples(o, &opts, &work).unwrap();
        let steps = super::super::classify::RULE_STEPS.with(|n| n.get());
        let annotations = LABELS + usize::from(rule);
        if rule {
            assert_eq!(found.count, CLASSES - 1);
            assert_eq!(found.triples.len(), 100);
            assert!(found.truncated);
            // the axioms, then a walk for each of the hundred listed copies
            assert_eq!(steps, axioms + 100 * annotations);
        } else {
            assert_eq!(found.count, 0);
            assert_eq!(steps, axioms + annotations);
        }
    }
}

#[cfg(unix)]
#[test]
fn atomic_staging_preserves_mode_respects_umask_and_follows_symlinks() {
    use std::os::unix::fs::PermissionsExt;

    let d = tempfile::tempdir().unwrap();
    let input = d.path().join("in.ofn");
    std::fs::write(&input, ONTO).unwrap();
    let w = read(&input);

    // 1. New output file gets the same umask-masked mode as File::create.
    let probe = d.path().join("probe.txt");
    std::fs::File::create(&probe).unwrap();
    let expected_new_mode = std::fs::metadata(&probe).unwrap().permissions().mode() & 0o777;
    let fresh = d.path().join("fresh.owx");
    w.write(&fresh).unwrap();
    let actual_new_mode = std::fs::metadata(&fresh).unwrap().permissions().mode() & 0o777;
    assert_eq!(actual_new_mode, expected_new_mode);

    // 2. Overwriting an existing readable file preserves its explicit mode (e.g. 0o644 / 0o640).
    let existing = d.path().join("shared.owx");
    std::fs::write(&existing, "old").unwrap();
    std::fs::set_permissions(&existing, std::fs::Permissions::from_mode(0o644)).unwrap();
    w.write(&existing).unwrap();
    assert_eq!(
        std::fs::metadata(&existing).unwrap().permissions().mode() & 0o777,
        0o644
    );
    let body = std::fs::read_to_string(&existing).unwrap();
    assert!(sparkles_owl::owx::parse(&body).is_ok());

    // 3. Writing through an existing symlink preserves the symlink and atomically updates its target.
    let target = d.path().join("real_target.owx");
    std::fs::write(&target, "stale").unwrap();
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o640)).unwrap();
    let link = d.path().join("link.owx");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    w.write(&link).unwrap();
    assert!(
        std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        std::fs::metadata(&target).unwrap().permissions().mode() & 0o777,
        0o640
    );
    let updated = std::fs::read_to_string(&target).unwrap();
    assert!(sparkles_owl::owx::parse(&updated).is_ok());

    // 4. Writing through a dangling symlink creates the target and keeps the symlink intact.
    let dangling_target = d.path().join("created_via_link.owx");
    let dangling = d.path().join("dangling.owx");
    std::os::unix::fs::symlink(&dangling_target, &dangling).unwrap();
    w.write(&dangling).unwrap();
    assert!(
        std::fs::symlink_metadata(&dangling)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert!(dangling_target.exists());
    assert!(sparkles_owl::owx::parse(&std::fs::read_to_string(&dangling_target).unwrap()).is_ok());

    // 5. Overwriting a read-only regular file (0o444) succeeds (mode applied after
    // serialization) and preserves 0o444.
    let readonly = d.path().join("readonly.owx");
    std::fs::write(&readonly, "old").unwrap();
    std::fs::set_permissions(&readonly, std::fs::Permissions::from_mode(0o444)).unwrap();
    w.write(&readonly).unwrap();
    assert_eq!(
        std::fs::metadata(&readonly).unwrap().permissions().mode() & 0o777,
        0o444
    );
    assert!(sparkles_owl::owx::parse(&std::fs::read_to_string(&readonly).unwrap()).is_ok());

    // 6. Cyclic symlink loops (self-loop and mutual loop) fail and preserve the links.
    let self_loop = d.path().join("self_loop.owx");
    std::os::unix::fs::symlink(&self_loop, &self_loop).unwrap();
    assert!(w.write(&self_loop).is_err());
    assert!(
        std::fs::symlink_metadata(&self_loop)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(std::fs::read_link(&self_loop).unwrap(), self_loop);

    let loop_a = d.path().join("loop_a.owx");
    let loop_b = d.path().join("loop_b.owx");
    std::os::unix::fs::symlink(&loop_b, &loop_a).unwrap();
    std::os::unix::fs::symlink(&loop_a, &loop_b).unwrap();
    assert!(w.write(&loop_a).is_err());
    assert!(
        std::fs::symlink_metadata(&loop_a)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(std::fs::read_link(&loop_a).unwrap(), loop_b);

    // 7. Non-regular destinations (directory, FIFO directly, symlink to FIFO) are refused
    // before staging and remain untouched.
    let dir_dest = d.path().join("dir.owx");
    std::fs::create_dir(&dir_dest).unwrap();
    assert!(w.write(&dir_dest).is_err());
    assert!(dir_dest.is_dir());

    let fifo = d.path().join("pipe.owx");
    let mkfifo_status = std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap();
    assert!(mkfifo_status.success());
    let fifo_link = d.path().join("pipe_link.owx");
    std::os::unix::fs::symlink(&fifo, &fifo_link).unwrap();
    assert!(w.write(&fifo).is_err());
    assert!(w.write(&fifo_link).is_err());
    assert!(
        !std::fs::symlink_metadata(&fifo)
            .unwrap()
            .file_type()
            .is_file()
    );
    assert!(
        std::fs::symlink_metadata(&fifo_link)
            .unwrap()
            .file_type()
            .is_symlink()
    );

    // 8. No staging directories are left behind in `d`.
    let leftover: Vec<_> = std::fs::read_dir(d.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with(".sparkles-owl-stage-")
        })
        .collect();
    assert!(leftover.is_empty(), "leftover staging dirs: {leftover:?}");
}

#[cfg(unix)]
#[test]
fn atomic_staging_private_dir_and_fresh_mode_under_permissive_umask() {
    use std::os::unix::fs::PermissionsExt;

    const CHILD_ENV: &str = "SPARKLES_TEST_STAGE_UMASK_CHILD";
    if std::env::var_os(CHILD_ENV).is_none() {
        let exe = std::env::current_exe().unwrap();
        let output = std::process::Command::new("sh")
                .args(["-c", "umask 002 && exec \"$@\"", "--"])
                .arg(&exe)
                .args([
                    "--exact",
                    "handles::ontology::transform::tests::atomic_staging_private_dir_and_fresh_mode_under_permissive_umask",
                    "--nocapture",
                ])
                .env(CHILD_ENV, "1")
                .output()
                .unwrap();
        assert!(
            output.status.success(),
            "permissive-umask child failed ({:?}):\nstdout:\n{}\nstderr:\n{}",
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    let d = tempfile::tempdir().unwrap();

    // Confirm the child process actually runs under permissive umask 002 (default
    // tempfile::Builder tempdir inherits 0o777 & !0o002 == 0o775), so a runner
    // umask of 077 cannot mask a regression.
    let default_dir = tempfile::Builder::new().tempdir_in(d.path()).unwrap();
    assert_eq!(
        std::fs::symlink_metadata(default_dir.path())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o775,
        "expected permissive umask 002 in child process"
    );
    drop(default_dir);

    // Staging directory must still be strictly private (0o700) under umask 002.
    let stage_dir = create_private_stage_dir(d.path()).unwrap();
    assert_eq!(
        std::fs::symlink_metadata(stage_dir.path())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700,
        "staging directory must be mode 0o700 even under permissive umask"
    );

    // Fresh staged file takes 0o666 & !0o002 == 0o664 inside the 0o700 directory;
    // existing-file staged file stays private 0o600 before serialization finishes.
    let fresh_tmp = create_staged_file(stage_dir.path(), false).unwrap();
    assert_eq!(
        std::fs::symlink_metadata(fresh_tmp.path())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o664
    );
    let existing_tmp = create_staged_file(stage_dir.path(), true).unwrap();
    assert_eq!(
        std::fs::symlink_metadata(existing_tmp.path())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    drop(fresh_tmp);
    drop(existing_tmp);
    drop(stage_dir);

    // End-to-end fresh write publishes with umask-masked mode 0o664.
    let input = d.path().join("in.ofn");
    std::fs::write(&input, ONTO).unwrap();
    let w = read(&input);
    let fresh_out = d.path().join("fresh.owx");
    w.write(&fresh_out).unwrap();
    assert_eq!(
        std::fs::symlink_metadata(&fresh_out)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o664
    );

    // Serialization failure preserves existing destination and leaves no stage dir.
    let bad_target = d.path().join("keep.owx");
    std::fs::write(&bad_target, "SENTINEL").unwrap();
    let bad_ax = Axiom::new(AxiomKind::AnnotationAssertion(
        sparkles_owl::AnnotationProperty::new(sparkles_owl::vocab::RDFS_LABEL),
        sparkles_owl::AnnotationSubject::Iri(sparkles_owl::Iri::new("http://ex.org/A").unwrap()),
        sparkles_owl::AnnotationValue::Literal(sparkles_owl::Literal::simple("bad\0nul")),
    ));
    let err = write_axioms_reported(
        &bad_target,
        OutputFormat::OwlXml,
        false,
        &BTreeMap::new(),
        &sparkles_owl::Header::default(),
        [&bad_ax],
    )
    .unwrap_err();
    assert!(err.to_string().contains("U+0000"), "{err}");
    assert_eq!(std::fs::read_to_string(&bad_target).unwrap(), "SENTINEL");

    let leftover: Vec<_> = std::fs::read_dir(d.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with(".sparkles-owl-stage-")
        })
        .collect();
    assert!(
        leftover.is_empty(),
        "leftover staging dirs after serialization error: {leftover:?}"
    );
}

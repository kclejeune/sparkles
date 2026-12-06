use super::{Mode, ReadOptions, cmp_key_display, read, read_admitted, read_graph};
use crate::model::*;
use oxrdf::{BaseDirection, BlankNode, NamedNode, NamedOrBlankNode, Term, Triple};
use oxrdfio::{RdfFormat, RdfParser};
use std::cell::Cell;

fn parse_rdfxml(xml: &str) -> Vec<Triple> {
    RdfParser::from_format(RdfFormat::RdfXml)
        .for_reader(xml.as_bytes())
        .map(|q| q.expect("rdf/xml").into())
        .collect()
}

fn parse_ttl(body: &str) -> Vec<Triple> {
    let src = format!(
        "@prefix : <http://example.org/> .\n\
         @prefix owl: <http://www.w3.org/2002/07/owl#> .\n\
         @prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .\n\
         @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n\
         @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n\
         {body}"
    );
    RdfParser::from_format(RdfFormat::Turtle)
        .for_reader(src.as_bytes())
        .map(|q| q.expect("turtle").into())
        .collect()
}

#[test]
fn cmp_key_display_matches_display_string_order() {
    let keys: Vec<NamedOrBlankNode> = vec![
        NamedNode::new_unchecked("http://example.org/a").into(),
        NamedNode::new_unchecked("http://example.org/a#b").into(),
        NamedNode::new_unchecked("http://example.org/a-b").into(),
        NamedNode::new_unchecked("http://example.org/a/b").into(),
        NamedNode::new_unchecked("http://example.org/a0").into(),
        NamedNode::new_unchecked("http://example.org/a_b").into(),
        NamedNode::new_unchecked("http://example.org/a~b").into(),
        NamedNode::new_unchecked("http://example.org/b").into(),
        BlankNode::new_unchecked("b0").into(),
        BlankNode::new_unchecked("b1").into(),
        BlankNode::new_unchecked("b10").into(),
        BlankNode::new_unchecked("z").into(),
    ];
    for a in &keys {
        for b in &keys {
            assert_eq!(
                cmp_key_display(a.as_ref(), b.as_ref()),
                a.to_string().cmp(&b.to_string()),
                "mismatch for {a} vs {b}"
            );
        }
    }
}

#[test]
fn strict_and_lenient_rdfxml_reads_preserve_axioms_annotations_and_diagnostics() {
    let rdfxml = r#"<?xml version="1.0"?>
<rdf:RDF
    xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"
    xmlns:rdfs="http://www.w3.org/2000/01/rdf-schema#"
    xmlns:owl="http://www.w3.org/2002/07/owl#"
    xmlns:xsd="http://www.w3.org/2001/XMLSchema#"
    xmlns:ex="http://example.org/">
  <owl:Ontology rdf:about="http://example.org/ont">
    <owl:versionIRI rdf:resource="http://example.org/ont/v1"/>
    <rdfs:comment>Ontology header note</rdfs:comment>
  </owl:Ontology>

  <owl:Class rdf:about="http://example.org/A">
    <rdfs:label>Class A</rdfs:label>
    <rdfs:subClassOf rdf:resource="http://example.org/B"/>
  </owl:Class>

  <owl:Class rdf:about="http://example.org/B"/>
  <owl:ObjectProperty rdf:about="http://example.org/r"/>

  <!-- Undeclared class U used in a subclass axiom -->
  <rdf:Description rdf:about="http://example.org/U">
    <rdfs:subClassOf rdf:resource="http://example.org/A"/>
  </rdf:Description>

  <!-- Reified axiom annotation on A subClassOf B -->
  <owl:Axiom>
    <owl:annotatedSource rdf:resource="http://example.org/A"/>
    <owl:annotatedProperty rdf:resource="http://www.w3.org/2000/01/rdf-schema#subClassOf"/>
    <owl:annotatedTarget rdf:resource="http://example.org/B"/>
    <rdfs:comment>Reified subclass comment</rdfs:comment>
  </owl:Axiom>

  <!-- Nested annotation on A rdfs:label "Class A" -->
  <owl:Annotation>
    <owl:annotatedSource rdf:resource="http://example.org/A"/>
    <owl:annotatedProperty rdf:resource="http://www.w3.org/2000/01/rdf-schema#label"/>
    <owl:annotatedTarget>Class A</owl:annotatedTarget>
    <rdfs:comment>Nested label note</rdfs:comment>
  </owl:Annotation>
</rdf:RDF>"#;

    let triples = parse_rdfxml(rdfxml);

    let strict = read_graph(
        triples.clone(),
        ReadOptions {
            mode: Mode::Strict,
            ..Default::default()
        },
    );
    let lenient = read_graph(
        triples.clone(),
        ReadOptions {
            mode: Mode::Lenient,
            ..Default::default()
        },
    );

    // Header and header annotations are owned by the header, not emitted as AnnotationAssertions.
    assert_eq!(
        strict.header.iri.as_ref().map(|n| n.as_str()),
        Some("http://example.org/ont")
    );
    assert_eq!(
        strict.header.version_iri.as_ref().map(|n| n.as_str()),
        Some("http://example.org/ont/v1")
    );
    assert_eq!(strict.header.annotations.len(), 1);
    assert_eq!(lenient.header, strict.header);
    assert!(strict.axioms.keys().all(|ax| !matches!(
        &ax.kind,
        AxiomKind::AnnotationAssertion(_, AnnotationSubject::Iri(s), _)
            if s.as_str() == "http://example.org/ont"
    )));

    // Reified SubClassOf(A, B) carries its annotation in both modes.
    let sub_ab = strict.axioms.keys().find(|ax| {
        matches!(
            &ax.kind,
            AxiomKind::SubClassOf(ClassExpression::Class(a), ClassExpression::Class(b))
                if a.as_str() == "http://example.org/A" && b.as_str() == "http://example.org/B"
        )
    });
    let sub_ab = sub_ab.expect("annotated SubClassOf(A, B)");
    assert_eq!(sub_ab.annotations.len(), 1);
    assert!(lenient.axioms.contains_key(sub_ab));

    // Nested annotation on A rdfs:label "Class A" is preserved on the AnnotationAssertion.
    let label_a = strict.axioms.keys().find(|ax| {
        matches!(
            &ax.kind,
            AxiomKind::AnnotationAssertion(p, AnnotationSubject::Iri(s), _)
                if p.as_str() == crate::vocab::RDFS_LABEL && s.as_str() == "http://example.org/A"
        )
    });
    let label_a = label_a.expect("nested AnnotationAssertion on A");
    assert_eq!(label_a.annotations.len(), 1);
    assert!(lenient.axioms.contains_key(label_a));

    // Undeclared U subClassOf A: unmapped error in strict, inferred Class + warning in lenient.
    assert_eq!(strict.error_count, 1);
    assert_eq!(strict.diagnostics.len(), 1);
    assert_eq!(strict.diagnostics[0].code, "unmapped");

    assert_eq!(lenient.error_count, 0);
    assert!(
        lenient
            .diagnostics
            .iter()
            .any(|d| d.code == "undeclared" && d.message.contains("http://example.org/U"))
    );
    assert!(lenient.axioms.keys().any(|ax| matches!(
        &ax.kind,
        AxiomKind::SubClassOf(ClassExpression::Class(u), ClassExpression::Class(a))
            if u.as_str() == "http://example.org/U" && a.as_str() == "http://example.org/A"
    )));

    // Repeated reads are byte-for-byte deterministic in axioms, origins, and diagnostics.
    let lenient_again = read_graph(
        triples,
        ReadOptions {
            mode: Mode::Lenient,
            ..Default::default()
        },
    );
    assert_eq!(lenient.axioms, lenient_again.axioms);
    assert_eq!(lenient.diagnostics, lenient_again.diagnostics);
    assert_eq!(lenient.unmapped, lenient_again.unmapped);
}

#[test]
fn duplicate_axioms_across_graphs_preserve_origin_order() {
    let g0 = parse_ttl(
        ":A a owl:Class . :B a owl:Class . \
         :A rdfs:subClassOf :B . \
         :A rdfs:label \"alpha\" . \
         :t1 a owl:TransitiveProperty . \
         :t2 a owl:ObjectProperty, owl:TransitiveProperty .",
    );
    let g1 = parse_ttl(":A rdfs:subClassOf :B . :A rdfs:label \"alpha\" .");
    let g2 = parse_ttl(":A rdfs:subClassOf :B . :A rdfs:label \"alpha\" .");

    let mut triples = Vec::new();
    let mut graph_of = Vec::new();
    for (g, batch) in [(0u32, g0), (1u32, g1), (2u32, g2)] {
        for tr in batch {
            triples.push(tr);
            graph_of.push(g);
        }
    }

    let ont = read(triples, graph_of, &[0], ReadOptions::default());
    assert_eq!(ont.error_count, 0);

    let sub_ax = Axiom::new(AxiomKind::SubClassOf(
        ClassExpression::Class(Class::new("http://example.org/A")),
        ClassExpression::Class(Class::new("http://example.org/B")),
    ));
    let sub_origins = ont.axioms.get(&sub_ax).expect("SubClassOf origins");
    let sub_graphs: Vec<u32> = sub_origins.iter().map(|o| o.graph).collect();
    assert_eq!(sub_graphs, vec![0, 1, 2]);
    assert!(sub_origins.windows(2).all(|w| w[0].main < w[1].main));

    let ann_ax = Axiom::new(AxiomKind::AnnotationAssertion(
        AnnotationProperty::new(crate::vocab::RDFS_LABEL),
        AnnotationSubject::Iri(NamedNode::new_unchecked("http://example.org/A")),
        AnnotationValue::Literal(Literal::simple("alpha")),
    ));
    let ann_origins = ont
        .axioms
        .get(&ann_ax)
        .expect("AnnotationAssertion origins");
    let ann_graphs: Vec<u32> = ann_origins.iter().map(|o| o.graph).collect();
    assert_eq!(ann_graphs, vec![0, 1, 2]);

    // Table 6 implied declaration kept for :t1 (no explicit ObjectProperty) and deduplicated for :t2.
    let decl_t1 = Axiom::declaration(Entity::ObjectProperty(ObjectProperty::new(
        "http://example.org/t1",
    )));
    let decl_t2 = Axiom::declaration(Entity::ObjectProperty(ObjectProperty::new(
        "http://example.org/t2",
    )));
    assert_eq!(ont.axioms[&decl_t1].len(), 1);
    assert!(ont.axioms[&decl_t1][0].triples.is_empty());
    assert_eq!(ont.axioms[&decl_t2].len(), 1);
    assert_eq!(ont.axioms[&decl_t2][0].triples.len(), 1);
}

#[test]
fn list_cycles_and_shared_blank_nodes_strict_vs_lenient() {
    // Cyclic list in owl:intersectionOf must terminate cleanly without mapping the cyclic list.
    let cyclic = parse_ttl(
        ":A a owl:Class . :B a owl:Class . :C a owl:Class . \
         :C owl:equivalentClass _:ce . \
         _:ce a owl:Class ; owl:intersectionOf _:l1 . \
         _:l1 rdf:first :A ; rdf:rest _:l2 . \
         _:l2 rdf:first :B ; rdf:rest _:l1 .",
    );
    for mode in [Mode::Strict, Mode::Lenient] {
        let ont = read_graph(
            cyclic.clone(),
            ReadOptions {
                mode,
                ..Default::default()
            },
        );
        assert!(
            !ont.axioms
                .keys()
                .any(|ax| matches!(ax.kind, AxiomKind::EquivalentClasses(_)))
        );
        assert!(!ont.unmapped.is_empty());
    }

    // Shared list cell vs shared class expression blank node.
    let shared = parse_ttl(
        ":A a owl:Class . :B a owl:Class . :C a owl:Class . :D a owl:Class . \
         :C rdfs:subClassOf _:shared_ce . \
         :D rdfs:subClassOf _:shared_ce . \
         _:shared_ce a owl:Class ; owl:intersectionOf _:l1 . \
         :A owl:equivalentClass [ a owl:Class ; owl:unionOf _:l1 ] . \
         _:l1 rdf:first :A ; rdf:rest _:l2 . \
         _:l2 rdf:first :B ; rdf:rest rdf:nil .",
    );

    let strict = read_graph(
        shared.clone(),
        ReadOptions {
            mode: Mode::Strict,
            ..Default::default()
        },
    );
    let lenient = read_graph(
        shared,
        ReadOptions {
            mode: Mode::Lenient,
            ..Default::default()
        },
    );

    // Strict rejects the shared list cell (ref_count > 1), so neither intersection nor union maps.
    assert!(strict.error_count > 0);
    assert!(
        strict
            .diagnostics
            .iter()
            .any(|d| d.code == "shared" && d.message.contains("structure"))
    );

    // Lenient warns once per shared blank node (structure + list cell) and maps all three axioms.
    assert_eq!(lenient.error_count, 0);
    let shared_diags: Vec<&str> = lenient
        .diagnostics
        .iter()
        .filter(|d| d.code == "shared")
        .map(|d| d.message.as_str())
        .collect();
    assert_eq!(shared_diags.len(), 2, "{shared_diags:?}");
    assert!(shared_diags[0].contains("structure"));
    assert!(shared_diags[1].contains("list cell"));
    assert!(
        lenient
            .axioms
            .keys()
            .any(|ax| matches!(ax.kind, AxiomKind::EquivalentClasses(_)))
    );
}

#[test]
fn lenient_multi_pass_typing_order_and_diagnostics() {
    let triples = parse_ttl(
        ":p1 rdfs:subPropertyOf :p2 . \
         :p2 rdfs:subPropertyOf :p3 . \
         :p3 a owl:ObjectProperty . \
         :A a owl:Class . \
         :A :note \"hello\" . \
         :x :dp \"42\"^^xsd:integer . \
         :x :op :y .",
    );

    let ont = read_graph(
        triples,
        ReadOptions {
            mode: Mode::Lenient,
            ..Default::default()
        },
    );
    assert_eq!(ont.error_count, 0);
    assert!(
        ont.typing
            .is("http://example.org/p1", EntityKind::ObjectProperty)
    );
    assert!(
        ont.typing
            .is("http://example.org/p2", EntityKind::ObjectProperty)
    );
    assert!(
        ont.typing
            .is("http://example.org/note", EntityKind::AnnotationProperty)
    );
    assert!(
        ont.typing
            .is("http://example.org/dp", EntityKind::DataProperty)
    );
    assert!(
        ont.typing
            .is("http://example.org/op", EntityKind::ObjectProperty)
    );

    // Undeclared diagnostics are emitted in deterministic sorted IRI order.
    let undeclared: Vec<&str> = ont
        .diagnostics
        .iter()
        .filter(|d| d.code == "undeclared")
        .map(|d| d.message.as_str())
        .collect();
    assert_eq!(undeclared.len(), 5, "{undeclared:?}");
    assert!(undeclared[0].contains("http://example.org/dp"));
    assert!(undeclared[1].contains("http://example.org/note"));
    assert!(undeclared[2].contains("http://example.org/op"));
    assert!(undeclared[3].contains("http://example.org/p1"));
    assert!(undeclared[4].contains("http://example.org/p2"));
}

#[test]
fn directional_literals_merge_origins_under_ord_equality() {
    let subj = NamedOrBlankNode::NamedNode(NamedNode::new_unchecked("http://example.org/A"));
    let rdf_type = NamedNode::new_unchecked(crate::vocab::RDF_TYPE);
    let owl_class = Term::NamedNode(NamedNode::new_unchecked(crate::vocab::OWL_CLASS));
    let label = NamedNode::new_unchecked(crate::vocab::RDFS_LABEL);
    let ltr = Term::Literal(
        oxrdf::Literal::new_directional_language_tagged_literal("text", "en", BaseDirection::Ltr)
            .unwrap(),
    );
    let rtl = Term::Literal(
        oxrdf::Literal::new_directional_language_tagged_literal("text", "en", BaseDirection::Rtl)
            .unwrap(),
    );

    let triples = vec![
        Triple::new(subj.clone(), rdf_type, owl_class),
        Triple::new(subj.clone(), label.clone(), ltr.clone()),
        Triple::new(subj.clone(), label.clone(), rtl),
        Triple::new(subj, label, ltr),
    ];
    let graph_of = vec![0, 0, 1, 2];

    let ont = read(triples, graph_of, &[0], ReadOptions::default());
    assert_eq!(ont.error_count, 0);

    let label_entries: Vec<_> = ont
        .axioms
        .iter()
        .filter(|(ax, _)| matches!(ax.kind, AxiomKind::AnnotationAssertion(..)))
        .collect();
    assert_eq!(label_entries.len(), 1, "expected a single merged map entry");
    let origins = label_entries[0].1;
    let graphs: Vec<u32> = origins.iter().map(|o| o.graph).collect();
    let mains: Vec<Option<usize>> = origins.iter().map(|o| o.main).collect();
    assert_eq!(graphs, vec![0, 1, 2]);
    assert_eq!(mains, vec![Some(1), Some(2), Some(3)]);
}

#[test]
fn duplicate_large_axioms_compact_across_chunk_boundary() {
    let subj = NamedOrBlankNode::NamedNode(NamedNode::new_unchecked("http://example.org/Big"));
    let rdf_type = NamedNode::new_unchecked(crate::vocab::RDF_TYPE);
    let owl_class = Term::NamedNode(NamedNode::new_unchecked(crate::vocab::OWL_CLASS));
    let comment = NamedNode::new_unchecked(crate::vocab::RDFS_COMMENT);
    let big_lit = Term::Literal(oxrdf::Literal::new_simple_literal("x".repeat(512 * 1024)));

    let mut triples = vec![Triple::new(subj.clone(), rdf_type, owl_class)];
    let mut graph_of = vec![0u32];
    for g in 0..40u32 {
        triples.push(Triple::new(subj.clone(), comment.clone(), big_lit.clone()));
        graph_of.push(g);
    }

    let ont = read(triples, graph_of, &[0], ReadOptions::default());
    assert_eq!(ont.error_count, 0);

    let comment_entries: Vec<_> = ont
        .axioms
        .iter()
        .filter(|(ax, _)| matches!(ax.kind, AxiomKind::AnnotationAssertion(..)))
        .collect();
    assert_eq!(comment_entries.len(), 1);
    let graphs: Vec<u32> = comment_entries[0].1.iter().map(|o| o.graph).collect();
    let expected: Vec<u32> = (0..40).collect();
    assert_eq!(graphs, expected);
}

#[test]
fn finalization_polls_admission_and_stops_on_cancellation() {
    let rdf_type = NamedNode::new_unchecked(crate::vocab::RDF_TYPE);
    let owl_class = Term::NamedNode(NamedNode::new_unchecked(crate::vocab::OWL_CLASS));
    let label = NamedNode::new_unchecked(crate::vocab::RDFS_LABEL);

    let mut triples = Vec::with_capacity(601);
    let subj0 = NamedOrBlankNode::NamedNode(NamedNode::new_unchecked("http://example.org/C0"));
    triples.push(Triple::new(subj0, rdf_type, owl_class));
    for i in 0..600usize {
        let subj = NamedOrBlankNode::NamedNode(NamedNode::new_unchecked(format!(
            "http://example.org/C{i}"
        )));
        let lit = Term::Literal(oxrdf::Literal::new_simple_literal(format!("label-{i}")));
        triples.push(Triple::new(subj, label.clone(), lit));
    }
    let graph_of = vec![0u32; triples.len()];

    let zero_polls = Cell::new(0usize);
    let res = read_admitted(triples, graph_of, &[0], ReadOptions::default(), &|bytes| {
        if bytes == 0 {
            let n = zero_polls.get() + 1;
            zero_polls.set(n);
            return n < 2;
        }
        true
    });
    assert!(res.is_none(), "expected cancellation during finalization");
    assert_eq!(zero_polls.get(), 2);
}

#[test]
fn single_axiom_read_polls_completion_admission() {
    let subj = NamedOrBlankNode::NamedNode(NamedNode::new_unchecked("http://example.org/Only"));
    let rdf_type = NamedNode::new_unchecked(crate::vocab::RDF_TYPE);
    let owl_class = Term::NamedNode(NamedNode::new_unchecked(crate::vocab::OWL_CLASS));
    let triples = vec![Triple::new(subj, rdf_type, owl_class)];
    let graph_of = vec![0u32];

    let zero_polls = Cell::new(0usize);
    let res = read_admitted(triples, graph_of, &[0], ReadOptions::default(), &|bytes| {
        if bytes == 0 {
            let n = zero_polls.get() + 1;
            zero_polls.set(n);
            return n < 2;
        }
        true
    });
    assert!(
        res.is_none(),
        "expected completion poll to refuse single-axiom read"
    );
    assert_eq!(zero_polls.get(), 2);
}

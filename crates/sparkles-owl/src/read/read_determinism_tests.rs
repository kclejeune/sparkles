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

fn property_chain(n: usize) -> Vec<Triple> {
    let mut body = String::from(":p0 a owl:ObjectProperty .\n");
    for i in 1..=n {
        body.push_str(&format!(":p{i} rdfs:subPropertyOf :p{} .\n", i - 1));
    }
    parse_ttl(&body)
}

#[test]
fn lenient_property_chain_converges_in_both_orders() {
    let mut triples = property_chain(100);
    let forward = read_graph(triples.clone(), ReadOptions::default());
    triples.reverse();
    let reverse = read_graph(triples.clone(), ReadOptions::default());
    assert_eq!(reverse.typing.inferred.len(), 100);
    assert_eq!(reverse.typing.inferred, forward.typing.inferred);
    assert_eq!(reverse.axioms.len(), forward.axioms.len());
    assert!(
        reverse
            .axioms
            .keys()
            .all(|ax| forward.axioms.contains_key(ax))
    );
    assert!(reverse.unmapped.is_empty());
    let strict = read_graph(
        triples,
        ReadOptions {
            mode: Mode::Strict,
            ..Default::default()
        },
    );
    assert!(strict.typing.inferred.is_empty());
}

#[test]
fn lenient_predicate_evidence_reaches_cycles_and_conflicts_are_stable() {
    let mut triples = parse_ttl(
        "
        :a :p 1 . :p rdfs:subPropertyOf :q . :q owl:equivalentProperty :r .
        :r rdfs:subPropertyOf :p .
        :x a owl:ObjectProperty . :y a owl:DatatypeProperty .
        :c rdfs:subPropertyOf :x, :y .
    ",
    );
    for _ in 0..2 {
        let result = read_graph(triples.clone(), ReadOptions::default());
        assert!(
            result
                .typing
                .is("http://example.org/c", EntityKind::ObjectProperty)
        );
        assert!(
            result
                .typing
                .is("http://example.org/r", EntityKind::DataProperty)
        );
        triples.reverse();
    }
}

#[test]
fn lenient_inference_admits_and_polls_linear_chain_work() {
    let mut triples = property_chain(512);
    triples.reverse();
    let graphs = vec![0; triples.len()];
    let calls = Cell::new(0);
    let bytes = Cell::new(0);
    let result = read_admitted(
        triples.clone(),
        graphs.clone(),
        &[0],
        ReadOptions::default(),
        &|n| {
            calls.set(calls.get() + 1);
            bytes.set(bytes.get() + n);
            true
        },
    )
    .unwrap();
    assert_eq!(result.typing.inferred.len(), 512);
    assert!(calls.get() < 32 * triples.len(), "{}", calls.get());
    assert!(bytes.get() < 8192 * triples.len(), "{}", bytes.get());
    let flat = super::PARSER_START
        + triples
            .iter()
            .map(|t| super::flat_bytes(t, Mode::Lenient, super::Scope::All))
            .sum::<usize>();
    let used = Cell::new(0);
    assert!(
        read_admitted(
            triples.clone(),
            graphs.clone(),
            &[0],
            ReadOptions::default(),
            &|n| {
                used.set(used.get() + n);
                used.get() <= flat
            }
        )
        .is_none()
    );
    let polls = Cell::new(0);
    assert!(
        read_admitted(triples, graphs, &[0], ReadOptions::default(), &|n| {
            if n == 0 {
                polls.set(polls.get() + 1);
            }
            polls.get() < 100
        })
        .is_none()
    );
    assert_eq!(polls.get(), 100);
}

#[test]
fn undeclared_samples_keep_input_order_and_count_repeated_positions_once() {
    for n in 7..=9 {
        let mut triples = parse_ttl(":z :z :z . :a :a :a .");
        let pair = triples.clone();
        for _ in 1..n {
            triples.extend(pair.clone());
        }
        let graphs = (0..n).flat_map(|i| [i, i]).collect();
        let o = read(triples, graphs, &[0], ReadOptions::default());
        let warnings: Vec<_> = o
            .diagnostics
            .iter()
            .filter(|d| d.code == "undeclared")
            .collect();
        assert_eq!(warnings.len(), 2);
        assert!(warnings[0].message.contains("/a>"));
        for (warning, offset) in warnings.iter().zip([1, 0]) {
            assert_eq!(
                warning.triples,
                (0..n.min(8) as usize)
                    .map(|i| 2 * i + offset)
                    .collect::<Vec<_>>()
            );
        }
    }
}

#[test]
fn terminology_inference_does_not_follow_assertion_evidence() {
    let mut triples = property_chain(20);
    triples.extend(parse_ttl(":a :x 1 . :x rdfs:subPropertyOf :y ."));
    triples.reverse();
    let o = super::read_graph_scoped(triples, ReadOptions::default(), super::Scope::Terminology);
    assert!(
        o.typing
            .is("http://example.org/p20", EntityKind::ObjectProperty)
    );
    assert!(o.typing.kinds("http://example.org/y").is_empty());
}

#[test]
fn functional_properties_use_literal_evidence_before_object_fallback() {
    let mut triples = parse_ttl(
        "
        :child rdfs:subPropertyOf :p .
        :p a owl:FunctionalProperty . :a :p 1 .
        :q a owl:FunctionalProperty . :other rdfs:subPropertyOf :q .
        :D owl:equivalentClass :E . :E owl:equivalentClass xsd:string .
    ",
    );
    for _ in 0..2 {
        let o = read_graph(triples.clone(), ReadOptions::default());
        assert!(
            o.typing
                .is("http://example.org/child", EntityKind::DataProperty)
        );
        assert!(
            o.typing
                .is("http://example.org/other", EntityKind::ObjectProperty)
        );
        assert!(o.typing.is("http://example.org/D", EntityKind::Datatype));
        triples.reverse();
    }
}

#[test]
fn class_and_property_roles_survive_later_inference_waves() {
    let mut triples = parse_ttl(
        ":p a rdfs:Class . :p rdfs:subPropertyOf :q .
         :q rdfs:subPropertyOf :r . :r a owl:ObjectProperty .",
    );
    for _ in 0..2 {
        let o = read_graph(triples.clone(), ReadOptions::default());
        let p = o.typing.kinds("http://example.org/p");
        assert!(p.has(EntityKind::Class) && p.has(EntityKind::ObjectProperty));
        assert_eq!(
            o.axiom_set()
                .filter(|ax| matches!(ax.kind, AxiomKind::SubObjectPropertyOf(..)))
                .count(),
            2
        );
        assert!(o.unmapped.is_empty());
        triples.reverse();
    }
}

#[test]
fn predicate_evidence_fills_only_a_missing_property_role() {
    let schema = parse_ttl(":p a rdfs:Class .");
    let terminology = read_graph(schema.clone(), ReadOptions::default());
    for (body, role) in [
        (":s :p 1 .", EntityKind::DataProperty),
        (":s :p :o .", EntityKind::ObjectProperty),
    ] {
        let assertion = parse_ttl(body).pop().unwrap();
        let mapped = terminology.map_assertion(&assertion).unwrap();
        let mut triples = schema.clone();
        triples.push(assertion);
        for _ in 0..2 {
            let o = read_graph(triples.clone(), ReadOptions::default());
            let p = o.typing.kinds("http://example.org/p");
            assert!(p.has(EntityKind::Class) && p.has(role));
            assert!(o.contains(&mapped));
            assert!(o.unmapped.is_empty());
            triples.reverse();
        }
    }
    let reserved = parse_ttl(":s owl:Thing :o .").pop().unwrap();
    assert!(terminology.map_assertion(&reserved).is_none());
    let assertion = parse_ttl(":s :p 1 .").pop().unwrap();
    for (declaration, mode) in [
        (":p a owl:Class, owl:ObjectProperty .", Mode::Lenient),
        (":p a owl:Class .", Mode::Strict),
    ] {
        let mut triples = parse_ttl(declaration);
        triples.push(assertion.clone());
        let o = read_graph(
            triples,
            ReadOptions {
                mode,
                ..Default::default()
            },
        );
        assert!(
            !o.typing
                .is("http://example.org/p", EntityKind::DataProperty)
        );
        assert!(o.map_assertion(&assertion).is_none());
        assert_eq!(o.unmapped.len(), 1);
    }
}

#[test]
fn declared_individuals_warn_once_for_each_repaired_name() {
    let mut triples = parse_ttl(
        ":z a owl:NamedIndividual, owl:FunctionalProperty .
         :a a owl:NamedIndividual, rdfs:Class .
         :p a owl:NamedIndividual, owl:ObjectProperty, owl:FunctionalProperty .",
    );
    for _ in 0..2 {
        let o = read_graph(triples.clone(), ReadOptions::default());
        assert!(o.unmapped.is_empty());
        assert_eq!(o.diagnostics.len(), 2, "{:?}", o.diagnostics);
        for (warning, name, kind) in [
            (&o.diagnostics[0], "a", "Class"),
            (&o.diagnostics[1], "z", "ObjectProperty"),
        ] {
            let iri = format!("http://example.org/{name}");
            assert_eq!(warning.code, "undeclared");
            assert!(warning.message.contains(&iri) && warning.message.contains(kind));
            let subject = NamedOrBlankNode::NamedNode(NamedNode::new_unchecked(iri));
            let samples: Vec<_> = triples
                .iter()
                .enumerate()
                .filter(|(_, t)| t.subject == subject)
                .map(|(i, _)| i)
                .collect();
            assert_eq!(warning.triples, samples);
        }
        let limited = read_graph(
            triples.clone(),
            ReadOptions {
                max_diagnostics: 1,
                ..Default::default()
            },
        );
        assert_eq!(limited.diagnostics, o.diagnostics[..1]);
        assert_eq!(limited.diagnostics_dropped, 1);
        triples.reverse();
    }
}

mod characteristics {
    use super::*;
    use crate::Ontology;
    use AxiomType::*;
    use EntityKind::{AnnotationProperty, DataProperty, ObjectProperty};
    use Mode::{Lenient, Strict};

    fn check_repairs(o: &Ontology, body: &str) {
        let repairs: Vec<_> = o
            .diagnostics
            .iter()
            .filter(|d| d.code == "undeclared")
            .collect();
        assert_eq!(repairs.len(), o.typing.inferred.len(), "{body}");
        for (iri, kinds) in &o.typing.inferred {
            let warning = repairs
                .iter()
                .find(|d| d.message.contains(&format!("<{iri}>")))
                .unwrap();
            for k in kinds.kinds() {
                assert!(warning.message.contains(k.name()), "{body}");
            }
            let samples: Vec<_> = o
                .triples
                .iter()
                .enumerate()
                .filter(|(_, t)| {
                    matches!(&t.subject, NamedOrBlankNode::NamedNode(n) if n.as_str() == iri)
                        || t.predicate.as_str() == iri
                        || matches!(&t.object, Term::NamedNode(n) if n.as_str() == iri)
                })
                .map(|(i, _)| i)
                .take(8)
                .collect();
            assert_eq!(warning.triples, samples, "{body}");
        }
    }

    // Compare the exact logical inventory and leftover triples in both orders.
    // The repair ordinals belong to the input order of each individual read.
    fn check(
        body: &str,
        mode: Mode,
        roles: &[(&str, EntityKind)],
        axioms: &[AxiomType],
        leftover: &str,
    ) -> Ontology {
        let triples = parse_ttl(body);
        let missing = parse_ttl(leftover);
        let mut want = axioms.to_vec();
        want.sort_unstable();
        let read = |ts| {
            let o = read_graph(
                ts,
                ReadOptions {
                    mode,
                    ..Default::default()
                },
            );
            for &(name, role) in roles {
                let kinds = o.typing.kinds(&format!("http://example.org/{name}"));
                for k in [ObjectProperty, DataProperty, AnnotationProperty] {
                    assert_eq!(kinds.has(k), k == role, "{name} {k:?} in {body}");
                }
            }
            let mut actual: Vec<_> = o
                .axiom_set()
                .map(|ax| ax.kind.axiom_type())
                .filter(|&ty| ty != Declaration)
                .collect();
            actual.sort_unstable();
            assert_eq!(actual, want, "{body}");
            assert_eq!(o.unmapped.len(), missing.len(), "{body} {:?}", o.unmapped);
            for &i in &o.unmapped {
                assert!(missing.contains(&o.triples[i]), "{body} {:?}", o.triples[i]);
            }
            assert_eq!(
                o.error_count,
                if mode == Strict { missing.len() } else { 0 },
                "{body}"
            );
            check_repairs(&o, body);
            o
        };
        let mut reversed = triples.clone();
        reversed.reverse();
        let o = read(triples);
        let reverse = read(reversed);
        assert_eq!(o.typing.inferred, reverse.typing.inferred, "{body}");
        assert!(o.axiom_set().eq(reverse.axiom_set()), "{body}");
        o
    }

    #[test]
    fn functional_uses_ignore_annotation_like_subjects() {
        for declaration in [
            "",
            ":p a owl:Class .",
            ":p a rdfs:Class .",
            ":p a owl:NamedIndividual .",
        ] {
            for subject in [
                "",
                ":s a owl:Class .",
                ":s a owl:Class, owl:NamedIndividual .",
            ] {
                for (value, data) in [
                    (":o", false),
                    ("_:o", false),
                    ("1", true),
                    ("\"text\"^^xsd:string", true),
                    ("\"text\"@en", true),
                ] {
                    let body = format!(
                        "{declaration} :p a owl:FunctionalProperty . {subject} :s :p {value} ."
                    );
                    let (role, characteristic, assertion) = if data {
                        (DataProperty, FunctionalDataProperty, DataPropertyAssertion)
                    } else {
                        (
                            ObjectProperty,
                            FunctionalObjectProperty,
                            ObjectPropertyAssertion,
                        )
                    };
                    let o = check(
                        &body,
                        Lenient,
                        &[("p", role)],
                        &[characteristic, assertion],
                        "",
                    );
                    assert_eq!(o.diagnostics.len(), 1);
                    let p = o.typing.kinds("http://example.org/p");
                    assert_eq!(p.has(EntityKind::Class), declaration.contains("Class"));
                    assert_eq!(
                        p.has(EntityKind::NamedIndividual),
                        declaration.contains("Individual")
                    );
                }
            }
        }
    }

    #[test]
    fn functional_components_combine_distant_uses_before_defaulting() {
        let schema = ":p a owl:FunctionalProperty . :r a owl:FunctionalProperty .
            :s a owl:Class . :q rdfs:subPropertyOf :p .
            :r owl:equivalentProperty :q . :p owl:propertyDisjointWith :r .";
        for (uses, role, leftover, count) in [
            ("", ObjectProperty, "", 0),
            (":s :q :o .", ObjectProperty, "", 1),
            (":s :q 1 .", DataProperty, "", 1),
            (":s :q 1 . :a :r 2 .", DataProperty, "", 2),
            (":s :q :o . :a :r :b .", ObjectProperty, "", 2),
            (":s :q 1 . :a :r :b .", ObjectProperty, ":s :q 1 .", 1),
            (":s :q 1 . :a :q :b .", ObjectProperty, ":s :q 1 .", 1),
        ] {
            let (mut expected, assertion) = if role == DataProperty {
                (
                    vec![
                        FunctionalDataProperty,
                        FunctionalDataProperty,
                        SubDataPropertyOf,
                        EquivalentDataProperties,
                        DisjointDataProperties,
                    ],
                    DataPropertyAssertion,
                )
            } else {
                (
                    vec![
                        FunctionalObjectProperty,
                        FunctionalObjectProperty,
                        SubObjectPropertyOf,
                        EquivalentObjectProperties,
                        DisjointObjectProperties,
                    ],
                    ObjectPropertyAssertion,
                )
            };
            expected.extend(std::iter::repeat_n(assertion, count));
            check(
                &format!("{schema} {uses}"),
                Lenient,
                &[("p", role), ("q", role), ("r", role)],
                &expected,
                leftover,
            );
        }
        for edges in [
            ":p rdfs:subPropertyOf :q . :q rdfs:subPropertyOf :r .",
            ":r rdfs:subPropertyOf :q . :q rdfs:subPropertyOf :p .",
        ] {
            check(
                &format!(":p a owl:FunctionalProperty . {edges} :s a owl:Class . :s :r 1 ."),
                Lenient,
                &[
                    ("p", DataProperty),
                    ("q", DataProperty),
                    ("r", DataProperty),
                ],
                &[
                    FunctionalDataProperty,
                    SubDataPropertyOf,
                    SubDataPropertyOf,
                    DataPropertyAssertion,
                ],
                "",
            );
        }
    }

    #[test]
    fn functional_component_work_is_bounded_and_local() {
        let mut triples = property_chain(512);
        triples.remove(0);
        for i in 0..=512 {
            triples.extend(parse_ttl(&format!(":p{i} a owl:FunctionalProperty .")));
        }
        triples.extend(parse_ttl(
            ":s a owl:Class . :s :p512 1 . :other a owl:FunctionalProperty . :a :other :b .",
        ));
        let n = triples.len();
        for _ in 0..2 {
            let calls = Cell::new(0);
            let bytes = Cell::new(0);
            let o = read_admitted(
                triples.clone(),
                vec![0; n],
                &[0],
                ReadOptions::default(),
                &|size| {
                    calls.set(calls.get() + 1);
                    bytes.set(bytes.get() + size);
                    calls.get() < 32 * n && bytes.get() < 8192 * n
                },
            )
            .unwrap();
            assert!(o.unmapped.is_empty());
            assert!(o.typing.is("http://example.org/p0", DataProperty));
            assert!(o.typing.is("http://example.org/other", ObjectProperty));
            triples.reverse();
        }
    }

    #[test]
    fn object_characteristics_and_table_six_declarations() {
        for (name, axiom, implied) in [
            ("Reflexive", ReflexiveObjectProperty, false),
            ("Irreflexive", IrreflexiveObjectProperty, false),
            ("Asymmetric", AsymmetricObjectProperty, false),
            ("Symmetric", SymmetricObjectProperty, true),
            ("Transitive", TransitiveObjectProperty, true),
            ("InverseFunctional", InverseFunctionalObjectProperty, true),
        ] {
            let characteristic = format!(":p a owl:{name}Property .");
            let body = format!(
                ":p a owl:NamedIndividual . {characteristic} :s a owl:Class . :s :p :o . :a :p 1 ."
            );
            for mode in [Lenient, Strict] {
                if !implied && mode == Strict {
                    let o = check(
                        &body,
                        mode,
                        &[],
                        &[],
                        &format!("{characteristic} :s :p :o . :a :p 1 ."),
                    );
                    assert!(o.typing.inferred.is_empty());
                    continue;
                }
                for extra in [
                    "",
                    ":p a owl:FunctionalProperty .",
                    ":p a owl:ObjectProperty .",
                ] {
                    let mut expected = vec![axiom, ObjectPropertyAssertion];
                    if extra.contains("Functional") {
                        expected.push(FunctionalObjectProperty);
                    }
                    let o = check(
                        &format!("{body} {extra}"),
                        mode,
                        &[("p", ObjectProperty)],
                        &expected,
                        ":a :p 1 .",
                    );
                    let declared = implied || extra.contains("ObjectProperty");
                    assert_eq!(o.typing.inferred.is_empty(), declared);
                    assert_eq!(o.len(), expected.len() + 2 + usize::from(declared));
                }
            }
        }
    }

    #[test]
    fn declared_and_structural_roles_precede_uses() {
        for (body, role, expected, leftover) in [
            (
                ":p a owl:ObjectProperty, owl:FunctionalProperty . :a :p 1 .",
                ObjectProperty,
                vec![FunctionalObjectProperty],
                ":a :p 1 .",
            ),
            (
                ":p a owl:DatatypeProperty, owl:FunctionalProperty . :a :p :o .",
                DataProperty,
                vec![FunctionalDataProperty],
                ":a :p :o .",
            ),
            (
                ":p a owl:DatatypeProperty, owl:FunctionalProperty . :a :p 1 .",
                DataProperty,
                vec![FunctionalDataProperty, DataPropertyAssertion],
                "",
            ),
            (
                ":p a owl:AnnotationProperty, owl:FunctionalProperty . :a :p 1 .",
                AnnotationProperty,
                vec![AnnotationAssertion],
                ":p a owl:FunctionalProperty .",
            ),
            (
                ":p a owl:DatatypeProperty, owl:AsymmetricProperty .",
                DataProperty,
                vec![],
                ":p a owl:AsymmetricProperty .",
            ),
        ] {
            for mode in [Lenient, Strict] {
                let o = check(body, mode, &[("p", role)], &expected, leftover);
                assert!(o.typing.inferred.is_empty());
            }
        }
        check(
            ":p a owl:FunctionalProperty . :p rdfs:range xsd:string . :a :p :o .",
            Lenient,
            &[("p", DataProperty)],
            &[FunctionalDataProperty, DataPropertyRange],
            ":a :p :o .",
        );
        check(
            ":p a owl:AsymmetricProperty . :p rdfs:range xsd:string .",
            Lenient,
            &[("p", ObjectProperty)],
            &[AsymmetricObjectProperty],
            ":p rdfs:range xsd:string .",
        );
        check(
            ":p a owl:FunctionalProperty . :p rdfs:subPropertyOf :q . :q a owl:AnnotationProperty .",
            Lenient,
            &[("p", ObjectProperty), ("q", AnnotationProperty)],
            &[FunctionalObjectProperty],
            ":p rdfs:subPropertyOf :q .",
        );
        check(
            ":p a owl:FunctionalProperty . :p rdfs:subPropertyOf :q .
             :q rdfs:subPropertyOf :r . :r a owl:AnnotationProperty . :s a owl:Class . :s :q 1 .",
            Lenient,
            &[
                ("p", DataProperty),
                ("q", DataProperty),
                ("r", AnnotationProperty),
            ],
            &[
                FunctionalDataProperty,
                SubDataPropertyOf,
                DataPropertyAssertion,
            ],
            ":q rdfs:subPropertyOf :r .",
        );
        let chain =
            ":p a owl:FunctionalProperty . :p rdfs:subPropertyOf :q . :q rdfs:subPropertyOf :r .";
        check(
            &format!("{chain} :r a owl:DatatypeProperty . :a :p :o ."),
            Lenient,
            &[("p", DataProperty), ("q", DataProperty)],
            &[FunctionalDataProperty, SubDataPropertyOf, SubDataPropertyOf],
            ":a :p :o .",
        );
        check(
            &format!("{chain} :r a owl:ObjectProperty . :a :p 1 ."),
            Lenient,
            &[("p", ObjectProperty), ("q", ObjectProperty)],
            &[
                FunctionalObjectProperty,
                SubObjectPropertyOf,
                SubObjectPropertyOf,
            ],
            ":a :p 1 .",
        );
    }

    #[test]
    fn ambiguous_restrictions_wait_for_functional_evidence() {
        for (filler, data) in [
            ("owl:cardinality 1", true),
            ("owl:hasValue 2", true),
            ("owl:someValuesFrom xsd:string", true),
            ("owl:hasValue :o", false),
            ("owl:hasSelf true", false),
            ("owl:someValuesFrom owl:Thing", false),
            ("owl:qualifiedCardinality 1 ; owl:onClass owl:Thing", false),
        ] {
            let body = format!(":p a owl:FunctionalProperty . :a :p 1 .
                :C a owl:Class ; rdfs:subClassOf [ a owl:Restriction ; owl:onProperty :p ; {filler} ] .");
            if data {
                check(
                    &body,
                    Lenient,
                    &[("p", DataProperty)],
                    &[FunctionalDataProperty, DataPropertyAssertion, SubClassOf],
                    "",
                );
            } else {
                check(
                    &body,
                    Lenient,
                    &[("p", ObjectProperty)],
                    &[FunctionalObjectProperty, SubClassOf],
                    ":a :p 1 .",
                );
            }
        }
    }

    #[test]
    fn ordinary_annotations_and_reserved_predicates_keep_their_roles() {
        check(
            ":p a owl:FunctionalProperty . :p :note \"text\" . :C a owl:Class . :C :label 1 .
               :a :mixed 1 . :a :mixed :o .",
            Lenient,
            &[
                ("p", ObjectProperty),
                ("note", AnnotationProperty),
                ("label", AnnotationProperty),
                ("mixed", AnnotationProperty),
            ],
            &[
                FunctionalObjectProperty,
                AnnotationAssertion,
                AnnotationAssertion,
                AnnotationAssertion,
                AnnotationAssertion,
            ],
            "",
        );
        let reserved = "owl:Thing a owl:FunctionalProperty .";
        let o = check(reserved, Lenient, &[], &[], reserved);
        assert!(o.typing.inferred.is_empty());
        let swrl = "<http://www.w3.org/2003/11/swrl#unknown>";
        let use_ = format!(":s {swrl} :o .");
        let o = check(&use_, Lenient, &[], &[], &use_);
        assert!(o.map_assertion(&o.triples[0]).is_none());
        for schema in [format!("{swrl} a owl:ObjectProperty ."), String::new()] {
            let assertion = if schema.is_empty() {
                ":s owl:topObjectProperty :o ."
            } else {
                &use_
            };
            let o = check(
                &format!("{schema} {assertion}"),
                Lenient,
                &[],
                &[ObjectPropertyAssertion],
                "",
            );
            let schema = read_graph(parse_ttl(&schema), ReadOptions::default());
            assert!(o.contains(&schema.map_assertion(&parse_ttl(assertion)[0]).unwrap()));
        }
    }
}

#[test]
fn inference_polls_across_short_scans_and_inside_absent_postings() {
    let triples = vec![parse_ttl(":s :p 1 .").pop().unwrap(); 96];
    let graphs = vec![0; triples.len()];
    let subject = triples[0].subject.as_ref();
    let refuse = |bytes| bytes != 0;
    let parser = super::Parser::new(
        &triples,
        &graphs,
        ReadOptions::default(),
        super::Scope::All,
        Some(&refuse),
    );
    for _ in 0..31 {
        assert!(
            parser
                .inference_objects(subject, "http://example.org/p")
                .next()
                .is_some()
        );
    }
    assert!(parser.inference_one(subject, "urn:absent").is_none());
    assert!(parser.refused.get());
    assert_eq!(parser.inference_steps.get(), 32);

    let mut parser = super::Parser::new(
        &triples,
        &graphs,
        ReadOptions::default(),
        super::Scope::All,
        Some(&refuse),
    );
    assert!(
        parser
            .typing
            .infer("http://example.org/p", EntityKind::DataProperty)
    );
    parser.warn_inferred();
    assert!(parser.refused.get());
    assert_eq!(parser.inference_steps.get(), 32);
    assert!(parser.diags.is_empty());
}

#[test]
fn lenient_disjoint_classes_in_an_import_keep_reserved_members() {
    let mut triples = parse_ttl(":root a owl:Ontology ; owl:imports :import . :A a owl:Class .");
    let mut graphs = vec![0; triples.len()];
    triples.extend(parse_ttl(
        ":import a owl:Ontology . [] a owl:AllDisjointClasses ; owl:members (:A rdf:Statement :B) .",
    ));
    graphs.resize(triples.len(), 1);
    let statement = "http://www.w3.org/1999/02/22-rdf-syntax-ns#Statement";
    let mapped = |o: &super::Ontology| {
        o.axiom_set().any(|a| {
            matches!(&a.kind, AxiomKind::DisjointClasses(items)
            if items.len() == 3 && items.iter().any(|c| matches!(c,
                ClassExpression::Class(Class(iri)) if iri.as_str() == statement)))
        })
    };
    let strict = read(
        triples.clone(),
        graphs.clone(),
        &[0],
        ReadOptions {
            mode: Mode::Strict,
            ..Default::default()
        },
    );
    assert!(!mapped(&strict));
    assert!(strict.error_count > 0);
    for _ in 0..2 {
        let o = read(
            triples.clone(),
            graphs.clone(),
            &[0],
            ReadOptions::default(),
        );
        assert!(mapped(&o), "{:?}", o.diagnostics);
        let warnings: Vec<_> = o
            .diagnostics
            .iter()
            .filter(|d| d.code == "undeclared")
            .collect();
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(warnings[0].message.contains("example.org/B"));
        assert!(warnings[1].message.contains(statement));
        triples.reverse();
        graphs.reverse();
    }
}

#[test]
fn unmapped_property_lists_warn_once_per_axiom_in_lexical_order() {
    let mut triples = parse_ttl(
        "_:z a owl:AllDisjointProperties ; owl:members (:a :b) .
         _:a a owl:AllDisjointProperties ; owl:members (:p :q) .",
    );
    for _ in 0..2 {
        let o = read_graph(triples.clone(), ReadOptions::default());
        let warnings: Vec<_> = o
            .diagnostics
            .iter()
            .filter(|d| d.code == "unmapped")
            .collect();
        assert_eq!(warnings.len(), 2);
        for (d, label) in warnings.iter().zip(["_:a", "_:z"]) {
            assert!(d.message.contains(label));
            assert_eq!(d.triples.len(), 1);
            assert_eq!(triples[d.triples[0]].subject.to_string(), label);
        }
        triples.reverse();
    }
}

#[test]
fn disjoint_lists_do_not_retype_reserved_predicates() {
    let triples = parse_ttl(
        ":A a owl:Class . _:bad a owl:AllDisjointClasses ; owl:members (:A rdf:type owl:imports) .",
    );
    let result = read_graph(triples, ReadOptions::default());
    for iri in [super::v::RDF_TYPE, super::v::OWL_IMPORTS] {
        assert!(!result.typing.is(iri, EntityKind::Class));
    }
    assert_eq!(
        result
            .diagnostics
            .iter()
            .filter(|d| d.code == "unmapped")
            .count(),
        1
    );
}

#[test]
fn unmapped_lists_deduplicate_type_triples_and_obey_diagnostic_limits() {
    let mut triples = parse_ttl(
        "_:z a owl:AllDisjointProperties ; owl:members (:a :b) .
         _:a a owl:AllDisjointProperties ; owl:members (:p :q) .",
    );
    triples.push(triples[0].clone());
    for _ in 0..2 {
        let o = read_graph(
            triples.clone(),
            ReadOptions {
                max_diagnostics: 1,
                ..Default::default()
            },
        );
        assert_eq!(o.diagnostics.len(), 1);
        assert_eq!(o.diagnostics[0].code, "unmapped");
        assert!(o.diagnostics[0].message.contains("_:a"));
        assert_eq!(o.diagnostics_dropped, 1);
        triples.reverse();
    }
    let graphs = vec![0; triples.len()];
    let refuse = |bytes| bytes == 0;
    let mut parser = super::Parser::new(
        &triples,
        &graphs,
        ReadOptions::default(),
        super::Scope::All,
        Some(&refuse),
    );
    parser.blank_axioms();
    assert!(parser.refused.get());
    assert!(parser.diags.is_empty());
}

#[test]
fn strict_index_skips_inference_predicates_and_defers_blank_references() {
    let triples = parse_ttl(
        ":p a owl:ObjectProperty . :a :p _:x . :b :p _:x . :ax owl:annotatedTarget _:x .",
    );
    let graphs = vec![0; triples.len()];
    let strict = super::Index::new(&triples, &graphs, Mode::Strict);
    assert!(strict.pred("http://example.org/p").is_empty());
    assert!(strict.by_s.get().is_none() && strict.refs.get().is_none());
    assert_eq!(strict.about(triples[1].subject.as_ref()), &[1]);
    assert!(strict.refs.get().is_none());
    let Term::BlankNode(b) = &triples[1].object else {
        unreachable!()
    };
    assert_eq!(strict.ref_triples(b.as_ref()), &[1, 2]);
    let lenient = super::Index::new(&triples, &graphs, Mode::Lenient);
    assert_eq!(lenient.pred("http://example.org/p"), &[1, 2]);
}

#[test]
fn admitted_taxonomy_covers_retained_mapping_and_bounds_flat_overhead() {
    let class = |i| NamedNode::new_unchecked(format!("https://example.org/taxonomy/C{i:08}"));
    let mut triples = Vec::with_capacity(8192);
    for i in 0..4096 {
        triples.push(Triple::new(
            class(i),
            NamedNode::new_unchecked(crate::vocab::RDF_TYPE),
            NamedNode::new_unchecked(crate::vocab::OWL_CLASS),
        ));
        if i > 0 {
            triples.push(Triple::new(
                class(i),
                NamedNode::new_unchecked(crate::vocab::RDFS_SUB_CLASS_OF),
                class((i - 1) / 4),
            ));
        }
    }
    let n = triples.len();
    let input = triples.capacity() * size_of::<Triple>()
        + n * size_of::<u32>()
        + triples.iter().map(super::triple_payload).sum::<usize>();
    let held = Cell::new(input);
    let ontology = read_admitted(
        triples,
        vec![0; n],
        &[0],
        ReadOptions::default(),
        &|bytes| {
            held.set(held.get() + bytes);
            true
        },
    )
    .unwrap();
    assert_eq!(ontology.len(), n);
    let retained = ontology.retained_bytes();
    assert!(held.get() >= retained, "{} < {retained}", held.get());
    assert!(
        held.get() <= retained * 8 / 5,
        "{} > 1.6 × {retained}",
        held.get()
    );
}

#[test]
fn admission_precedes_the_first_axiom_leaf_and_large_annotation_copy() {
    let triples = parse_ttl(":C a owl:Class .");
    let flat =
        super::PARSER_START + super::flat_bytes(&triples[0], Mode::Lenient, super::Scope::All);
    let left =
        Cell::new(flat + crate::classify::btree_map_bytes::<Axiom, Vec<super::Origin>>(1) - 1);
    assert!(
        read_admitted(triples, vec![0], &[0], ReadOptions::default(), &|bytes| {
            let Some(rest) = left.get().checked_sub(bytes) else {
                return false;
            };
            left.set(rest);
            true
        })
        .is_none()
    );
    let triples = parse_ttl(&format!(":C rdfs:label \"{}\" .", "x".repeat(1 << 20)));
    let first = Cell::new(true);
    assert!(
        read_admitted(triples, vec![0], &[0], ReadOptions::default(), &|bytes| {
            assert!(first.replace(false));
            bytes < 1 << 20
        })
        .is_none()
    );
    assert!(!first.get());
}

#[test]
fn nested_annotation_expansion_can_be_refused_after_the_flat_input_fits() {
    let triples = parse_ttl(&format!(
        r#"
        :C rdfs:label "class" .
        _:outer a owl:Annotation ; owl:annotatedSource :C ;
            owl:annotatedProperty rdfs:label ; owl:annotatedTarget "class" ;
            rdfs:comment "{}" .
    "#,
        "x".repeat(1 << 16)
    ));
    let n = triples.len();
    let charge = super::PARSER_START
        + triples
            .iter()
            .map(|t| super::flat_bytes(t, Mode::Lenient, super::Scope::All))
            .sum::<usize>();
    let used = Cell::new(0);
    assert!(
        read_admitted(
            triples,
            vec![0; n],
            &[0],
            ReadOptions::default(),
            &|bytes| {
                used.set(used.get() + bytes);
                used.get() <= charge + (1 << 16)
            }
        )
        .is_none()
    );
    assert!(used.get() > charge + (1 << 16));
}

#[test]
fn a_shared_nested_list_cannot_multiply_a_large_operand_outside_admission() {
    let iri = format!("urn:{}", "x".repeat(16 << 10));
    let mut body = format!(
        "<{iri}> a owl:Class . :A a owl:Class . :B a owl:Class .
         _:inner owl:intersectionOf ( :A <{iri}> ) .
         _:outer owl:unionOf ( :B _:inner ) ."
    );
    for i in 0..64 {
        body.push_str(&format!(" :C{i} a owl:Class ; rdfs:subClassOf _:outer ."));
    }
    let triples = parse_ttl(&body);
    let n = triples.len();
    let full = read_graph(triples.clone(), ReadOptions::default());
    assert_eq!(
        full.axiom_set()
            .filter(|ax| matches!(ax.kind, AxiomKind::SubClassOf(..)))
            .count(),
        64
    );
    let limit = 512 << 10;
    assert!(full.retained_bytes() > limit);
    let used = Cell::new(0);
    let result = read_admitted(
        triples,
        vec![0; n],
        &[0],
        ReadOptions::default(),
        &|bytes| {
            used.set(used.get() + bytes);
            used.get() <= limit
        },
    );
    assert!(result.is_none());
    assert!(used.get() > limit);
}

#[test]
fn admission_charges_undeclared_names_in_typing_warnings_and_axioms() {
    let len = 128 << 10;
    let class = |c| NamedNode::new_unchecked(format!("urn:{c}{}", "x".repeat(len)));
    let edge = Triple::new(
        class('a'),
        NamedNode::new_unchecked(crate::vocab::RDFS_SUB_CLASS_OF),
        class('b'),
    );
    // The input is separately owned. Five copies cannot hold both names
    // in the inferred keys, the warning messages and the resulting axiom.
    let read_with = |limit| {
        let held = Cell::new(0);
        let o = read_admitted(
            vec![edge.clone()],
            vec![0],
            &[0],
            ReadOptions::default(),
            &|n| {
                held.set(held.get() + n);
                held.get() <= limit
            },
        );
        (o, held.get())
    };
    assert!(read_with(5 * len).0.is_none());
    let (o, bytes) = read_with(usize::MAX);
    let o = o.unwrap();
    assert_eq!(o.typing.inferred.len(), 2);
    assert_eq!(o.diagnostics.len(), 2);
    assert_eq!(o.len(), 1);
    let input = size_of::<Triple>() + size_of::<u32>() + super::triple_payload(&edge);
    assert!(bytes + input >= o.retained_bytes());
}

#[test]
fn admission_bounds_swrl_declarations_across_graphs_and_repeated_uses() {
    let mut triples = parse_ttl(&format!(
        "@prefix s: <http://www.w3.org/2003/11/swrl#> .
        :A a owl:Class . :x a s:Variable .
        :atom a s:ClassAtom ; s:classPredicate :A ; s:argument1 :x .
        :rule a s:Imp ; s:body ( {} ) ; s:head ( :atom ) .
        :other a s:Imp ; s:body ( :atom ) ; s:head ( :atom ) .",
        ":atom ".repeat(128)
    ));
    let declaration = triples
        .iter()
        .find(|t| {
            matches!(&t.object, Term::NamedNode(n) if n.as_str() == crate::vocab::SWRL_VARIABLE)
        })
        .unwrap()
        .clone();
    let mut graphs = vec![0; triples.len()];
    for graph in 1..1024 {
        triples.push(declaration.clone());
        graphs.push(graph);
    }
    let n = triples.len();
    let flat = super::PARSER_START
        + triples
            .iter()
            .map(|t| super::flat_bytes(t, Mode::Lenient, super::Scope::All))
            .sum::<usize>();
    // Room for the atoms and linear origins, less than the 128 × 1024
    // indices that appending each declaration per use would require.
    let left = Cell::new(flat + (512 << 10));
    let o = read_admitted(triples, graphs, &[0], ReadOptions::default(), &|bytes| {
        let Some(rest) = left.get().checked_sub(bytes) else {
            return false;
        };
        left.set(rest);
        true
    })
    .unwrap();
    let mut declarations = 0;
    let mut rules = 0;
    for (ax, origins) in &o.axioms {
        let AxiomKind::DlSafeRule(rule) = &ax.kind else {
            continue;
        };
        assert!(matches!(
            rule.body[0],
            SwrlAtom::ClassAtom(_, SwrlIArg::Variable(_))
        ));
        rules += 1;
        for origin in origins {
            assert!(origin.triples.capacity() <= 4 * n);
            declarations += origin
                .triples
                .iter()
                .filter(|&&i| o.triples[i] == declaration)
                .count();
        }
    }
    assert_eq!(rules, 2);
    assert_eq!(declarations, 1024);
}

#[test]
fn flat_windows_preserve_duplicate_origins_and_mixed_structures() {
    let mut triples = parse_ttl(":a a owl:Class . :b a owl:Class . :a rdfs:subClassOf :b .");
    let repeated = triples[2].clone();
    triples.resize(32769, repeated);
    triples.extend(parse_ttl(
        ":p a owl:ObjectProperty . :a rdfs:subClassOf [ a owl:Restriction ; owl:onProperty :p ; owl:someValuesFrom :b ] . :a rdfs:label \"alpha\" .",
    ));
    let graphs: Vec<_> = (0..triples.len()).map(|i| (i % 2) as u32).collect();
    for mode in [Mode::Lenient, Mode::Strict] {
        let o = read(
            triples.clone(),
            graphs.clone(),
            &[0, 1],
            ReadOptions {
                mode,
                ..Default::default()
            },
        );
        let origins = o.axioms.values().max_by_key(|v| v.len()).unwrap();
        assert_eq!(origins.len(), 32767);
        for (i, origin) in (2..32769).zip(origins) {
            assert_eq!(origin.main, Some(i));
            assert_eq!(origin.graph, graphs[i]);
            assert_eq!(origin.triples, [i]);
        }
        assert!(o.axioms.keys().any(|ax| matches!(
            ax.kind,
            AxiomKind::SubClassOf(_, ClassExpression::ObjectSomeValuesFrom(..))
        )));
        assert!(
            o.axioms
                .keys()
                .any(|ax| matches!(ax.kind, AxiomKind::AnnotationAssertion(..)))
        );
    }
}

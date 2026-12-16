use super::*;
use crate::access::{GraphAccess, GraphRule, Graphs};
use crate::branch::BranchOptions;
use crate::handles::ontology::classify::{
    self, ASSERTION_DIFF_HITS, ASSERTION_SCAN_HITS, BEFORE_ADMIT, ClassifyRequest,
    REFUSE_ADMISSION, RETAINED_PATCH_LOOP_RESIZES, RETYPED_REMAP_CANCEL,
    RETYPED_REMAP_CANCEL_AFTER, RETYPED_REMAP_OFF, RETYPED_REMAPS,
};
use crate::handles::ontology::dl_query::{DlAnswers, DlQueryRequest, DlReasoning};
use crate::store::Store;
use crate::{Dataset, DatasetOptions};
use sparkles_core::sparql::pool::QueryPool;
use sparkles_owl::classify::{Consistency, Taxonomy};
use sparkles_owl::read::Mode;
use sparkles_owl::{Class, ClassExpression, Individual};
use sparkles_reasoner::inputs::{GraphRef, ImportMode};
use std::collections::BTreeSet;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc;
use std::time::{Duration, Instant};

const P: &str = "PREFIX : <http://ex.org/>
PREFIX owl: <http://www.w3.org/2002/07/owl#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>
";

fn taxonomy_pairs(t: &Taxonomy) -> BTreeSet<(String, String)> {
    let mut out = BTreeSet::new();
    for c in t.classes() {
        if let Some(n) = t.node_of(c) {
            for anc in t.ancestors(n) {
                for sup in &t.node(anc).classes {
                    out.insert((c.as_str().to_string(), sup.as_str().to_string()));
                }
            }
        }
        for eq in t.equivalents(c) {
            out.insert((c.as_str().to_string(), eq.as_str().to_string()));
        }
    }
    out
}

fn assert_parity_with_fresh(
    ds: &Dataset,
    r: &OntologyRequest,
    el_only: bool,
    step: &str,
) -> classify::Classified {
    let c = ClassifyRequest {
        assertions: true,
        el_only,
        threads: 1,
        ..Default::default()
    };
    let kept = ds.ontology().classify(r, &c, &opts()).unwrap();
    let fresh = ds
        .ontology()
        .classify(
            r,
            &c,
            &QueryOptions {
                no_cache: true,
                ..opts()
            },
        )
        .unwrap();
    assert_eq!(
        kept.classification.consistent, fresh.classification.consistent,
        "{step} (el_only={el_only}): consistent mismatch"
    );
    assert_eq!(
        kept.classification.consistency, fresh.classification.consistency,
        "{step} (el_only={el_only}): consistency mismatch"
    );
    assert_eq!(
        kept.classification.complete, fresh.classification.complete,
        "{step} (el_only={el_only}): complete mismatch"
    );
    assert_eq!(
        kept.classification.complete_for_taken, fresh.classification.complete_for_taken,
        "{step} (el_only={el_only}): complete_for_taken mismatch"
    );
    assert_eq!(
        kept.classification.incomplete, fresh.classification.incomplete,
        "{step} (el_only={el_only}): incomplete mismatch"
    );
    assert_eq!(
        kept.excluded.as_ref(),
        fresh.excluded.as_ref(),
        "{step} (el_only={el_only}): excluded mismatch"
    );
    assert_eq!(
        kept.classification.stats.unmapped, fresh.classification.stats.unmapped,
        "{step} (el_only={el_only}): unmapped count mismatch"
    );
    assert_eq!(
        kept.classification.unmapped.triples, fresh.classification.unmapped.triples,
        "{step} (el_only={el_only}): unmapped triples mismatch"
    );
    assert_eq!(
        taxonomy_pairs(&kept.classification.taxonomy),
        taxonomy_pairs(&fresh.classification.taxonomy),
        "{step} (el_only={el_only}): taxonomy mismatch"
    );
    assert_eq!(
        kept.publication.content_fingerprint, fresh.publication.content_fingerprint,
        "{step} (el_only={el_only}): content_fingerprint mismatch"
    );
    kept
}

#[test]
fn kept_assertions_targeted_edits_match_fresh_and_use_log_diff() {
    let base = "
        :A a owl:Class . :B a owl:Class . :C a owl:Class . :D a owl:Class .
        :E a owl:Class . :F a owl:Class .
        :r a owl:ObjectProperty . :s a owl:ObjectProperty .
        :r rdfs:subPropertyOf :s .
        :dp a owl:DatatypeProperty , owl:FunctionalProperty .
        :A owl:disjointWith :B .
        :E owl:equivalentClass [ a owl:Restriction ; owl:onProperty :s ; owl:someValuesFrom :C ] .
        :F owl:equivalentClass [ a owl:Class ; owl:oneOf ( :ind1 ) ] .
        :F rdfs:subClassOf :D .
        :ind1 a owl:NamedIndividual , :A .
        :ind2 a owl:NamedIndividual , :C .
        :ind3 a owl:NamedIndividual .
    ";
    for is_persistent in [true, false] {
        for el_only in [false, true] {
            let _dir;
            let ds = if is_persistent {
                let (d, ds) = persistent(base);
                _dir = Some(d);
                ds
            } else {
                _dir = None;
                ds(base)
            };

            let first = assert_parity_with_fresh(&ds, &req(), el_only, "initial");
            assert!(first.retained);
            assert!(!first.reused);
            assert!(first.classification.consistent);

            // Second read at same commit reuses publication directly.
            let same = ds
                .ontology()
                .classify(
                    &req(),
                    &ClassifyRequest {
                        assertions: true,
                        el_only,
                        threads: 1,
                        ..Default::default()
                    },
                    &opts(),
                )
                .unwrap();
            assert!(same.reused);
            assert_eq!(same.publication.id, first.publication.id);

            // 1. Add ClassAssertion making ontology inconsistent via DisjointClasses, then remove it.
            let diffs_before = ASSERTION_DIFF_HITS.with(|c| c.get());
            ds.update(&format!("{P} INSERT DATA {{ :ind1 a :B . }}"))
                .unwrap();
            let c1 = assert_parity_with_fresh(&ds, &req(), el_only, "inconsistent-class");
            assert!(!c1.classification.consistent);
            assert!(c1.retained);
            if is_persistent {
                assert!(
                    ASSERTION_DIFF_HITS.with(|c| c.get()) > diffs_before,
                    "persistent assertion-only edit must use log diff path"
                );
            }

            let diffs_before = ASSERTION_DIFF_HITS.with(|c| c.get());
            ds.update(&format!("{P} DELETE DATA {{ :ind1 a :B . }}"))
                .unwrap();
            let c2 = assert_parity_with_fresh(&ds, &req(), el_only, "recover-class");
            assert!(c2.classification.consistent);
            if is_persistent {
                assert!(ASSERTION_DIFF_HITS.with(|c| c.get()) > diffs_before);
            }

            // 2. ObjectPropertyAssertion add & remove.
            ds.update(&format!("{P} INSERT DATA {{ :ind1 :r :ind2 . }}"))
                .unwrap();
            let _ = assert_parity_with_fresh(&ds, &req(), el_only, "add-opa");
            ds.update(&format!("{P} DELETE DATA {{ :ind1 :r :ind2 . }}"))
                .unwrap();
            let _ = assert_parity_with_fresh(&ds, &req(), el_only, "remove-opa");

            // 3. SameIndividual with symmetric duplicate triples: deleting one must keep the equality!
            ds.update(&format!(
                "{P} INSERT DATA {{ :ind3 a :B . :ind1 owl:sameAs :ind3 . :ind3 owl:sameAs :ind1 . }}"
            ))
            .unwrap();
            let c_same_both =
                assert_parity_with_fresh(&ds, &req(), el_only, "same-individual-both");
            assert!(!c_same_both.classification.consistent);
            ds.update(&format!("{P} DELETE DATA {{ :ind1 owl:sameAs :ind3 . }}"))
                .unwrap();
            let c_same_one =
                assert_parity_with_fresh(&ds, &req(), el_only, "same-individual-one-remaining");
            assert!(
                !c_same_one.classification.consistent,
                "symmetric owl:sameAs triple still present must keep inconsistency"
            );
            ds.update(&format!(
                "{P} DELETE DATA {{ :ind3 owl:sameAs :ind1 . :ind3 a :B . }}"
            ))
            .unwrap();
            let c_same_none =
                assert_parity_with_fresh(&ds, &req(), el_only, "same-individual-recovered");
            assert!(c_same_none.classification.consistent);

            // 4. DifferentIndividuals with symmetric duplicate triples + SameIndividual clash.
            ds.update(&format!(
                "{P} INSERT DATA {{ :ind1 owl:differentFrom :ind2 . :ind2 owl:differentFrom :ind1 . :ind1 owl:sameAs :ind2 . }}"
            ))
            .unwrap();
            let c_diff = assert_parity_with_fresh(&ds, &req(), el_only, "diff-and-same");
            assert!(!c_diff.classification.consistent);
            ds.update(&format!(
                "{P} DELETE DATA {{ :ind1 owl:differentFrom :ind2 . }}"
            ))
            .unwrap();
            let c_diff_one = assert_parity_with_fresh(&ds, &req(), el_only, "diff-one-remaining");
            assert!(!c_diff_one.classification.consistent);
            ds.update(&format!(
                "{P} DELETE DATA {{ :ind2 owl:differentFrom :ind1 . :ind1 owl:sameAs :ind2 . }}"
            ))
            .unwrap();
            let c_diff_rec = assert_parity_with_fresh(&ds, &req(), el_only, "diff-recovered");
            assert!(c_diff_rec.classification.consistent);

            // 5. NegativeObjectPropertyAssertion add & remove.
            ds.update(&format!(
                "{P} INSERT DATA {{
                    :ind1 :r :ind2 .
                    _:npa a owl:NegativePropertyAssertion ;
                          owl:sourceIndividual :ind1 ;
                          owl:assertionProperty :s ;
                          owl:targetIndividual :ind2 .
                }}"
            ))
            .unwrap();
            let c_npa = assert_parity_with_fresh(&ds, &req(), el_only, "npa-inconsistent");
            assert!(!c_npa.classification.consistent);
            ds.update(&format!(
                "{P} DELETE WHERE {{
                    ?n a owl:NegativePropertyAssertion ;
                       owl:sourceIndividual :ind1 ;
                       owl:assertionProperty :s ;
                       owl:targetIndividual :ind2 .
                }}"
            ))
            .unwrap();
            ds.update(&format!("{P} DELETE DATA {{ :ind1 :r :ind2 . }}"))
                .unwrap();
            let c_npa_rec = assert_parity_with_fresh(&ds, &req(), el_only, "npa-recovered");
            assert!(c_npa_rec.classification.consistent);

            // 6. Declaration(NamedIndividual) + ClassAssertion (fast typing-compatible path).
            let diffs_before = ASSERTION_DIFF_HITS.with(|c| c.get());
            ds.update(&format!(
                "{P} INSERT DATA {{ :ind_new a owl:NamedIndividual , :A . }}"
            ))
            .unwrap();
            let _ = assert_parity_with_fresh(&ds, &req(), el_only, "decl-named-ind");
            if is_persistent {
                assert!(
                    ASSERTION_DIFF_HITS.with(|c| c.get()) > diffs_before,
                    "adding unpunned NamedIndividual declaration must stay on log diff path"
                );
            }

            // 7. DataPropertyAssertion (functional data property inconsistency & recovery).
            ds.update(&format!(
                "{P} INSERT DATA {{ :ind1 :dp \"1\"^^xsd:integer , \"2\"^^xsd:integer . }}"
            ))
            .unwrap();
            let _ = assert_parity_with_fresh(&ds, &req(), el_only, "data-prop-clash");
            ds.update(&format!(
                "{P} DELETE DATA {{ :ind1 :dp \"2\"^^xsd:integer . }}"
            ))
            .unwrap();
            let _ = assert_parity_with_fresh(&ds, &req(), el_only, "data-prop-recover");

            // 8. Anonymous individual assertion (including SWRL-style bnode assertion).
            ds.update(&format!("{P} INSERT DATA {{ _:anon1 a :A , :B . }}"))
                .unwrap();
            let c_anon = assert_parity_with_fresh(&ds, &req(), el_only, "anon-inconsistent");
            assert!(!c_anon.classification.consistent);
            ds.update(&format!(
                "{P} DELETE {{ ?b a :A ; a :B . }} WHERE {{ ?b a :A ; a :B . FILTER(isBlank(?b)) }}"
            ))
            .unwrap();
            let c_anon_rec = assert_parity_with_fresh(&ds, &req(), el_only, "anon-recovered");
            assert!(c_anon_rec.classification.consistent);

            // 9. Mixed terminology + assertion edit in one commit.
            ds.update(&format!(
                "{P} INSERT DATA {{ :C rdfs:subClassOf :D . :ind2 a :A . }}"
            ))
            .unwrap();
            let _ = assert_parity_with_fresh(&ds, &req(), el_only, "mixed-tbox-abox");

            // 10. Annotated assertion gaining and losing annotation (tests `inner.mains` fallback).
            ds.update(&format!(
                "{P} INSERT DATA {{
                    _:ax a owl:Axiom ;
                         owl:annotatedSource :ind1 ;
                         owl:annotatedProperty rdf:type ;
                         owl:annotatedTarget :A ;
                         rdfs:comment \"note\" .
                }}"
            ))
            .unwrap();
            let _ = assert_parity_with_fresh(&ds, &req(), el_only, "annotated-assertion-add");
            ds.update(&format!("{P} DELETE WHERE {{ ?ax a owl:Axiom ; ?p ?o . }}"))
                .unwrap();
            let _ = assert_parity_with_fresh(&ds, &req(), el_only, "annotated-assertion-remove");

            // 10b. Orphan reification followed by adding its main triple (must not reuse
            // terminology across the commit because `mains` gains the new triple).
            ds.update(&format!(
                "{P} INSERT DATA {{
                    _:orphan a owl:Axiom ;
                             owl:annotatedSource :ind_orp ;
                             owl:annotatedProperty :r ;
                             owl:annotatedTarget :ind2 ;
                             rdfs:comment \"orphan\" .
                }}"
            ))
            .unwrap();
            let _ = assert_parity_with_fresh(&ds, &req(), el_only, "orphan-reif-before-main");
            ds.update(&format!("{P} INSERT DATA {{ :ind_orp :r :ind2 . }}"))
                .unwrap();
            let _ = assert_parity_with_fresh(&ds, &req(), el_only, "orphan-reif-main-added");
            ds.update(&format!(
                "{P} DELETE DATA {{ :ind_orp :r :ind2 . }} ; DELETE WHERE {{ ?ax a owl:Axiom ; ?p ?o . }}"
            ))
            .unwrap();
            let _ = assert_parity_with_fresh(&ds, &req(), el_only, "orphan-reif-cleaned");

            // 11. A NamedIndividual declaration leaves the property kind open.
            // Lenient mapping still reads the resource-valued triple as an object assertion.
            ds.update(&format!("{P} INSERT DATA {{ :ind1 :pun :ind2 . }}"))
                .unwrap();
            let before =
                assert_parity_with_fresh(&ds, &req(), el_only, "undeclared-pred-before-pun");
            assert_eq!(before.classification.stats.unmapped, 0);
            let (diffs, scans, remaps) = paths();
            ds.update(&format!(
                "{P} INSERT DATA {{ :pun a owl:NamedIndividual . }}"
            ))
            .unwrap();
            let punned = assert_parity_with_fresh(&ds, &req(), el_only, "punned-named-ind");
            assert_eq!(punned.classification.stats.unmapped, 0);
            if is_persistent {
                assert_eq!(paths(), (diffs + 1, scans, remaps + 1));
            } else {
                // In-memory stores have no commit log to diff.
                assert_eq!(paths(), (diffs, scans + 1, remaps));
            }

            // An explicit data property cannot take :ind2 as its value. Moving
            // the assertion into the unmapped triples requires a full scan.
            let (diffs, scans, remaps) = paths();
            ds.update(&format!(
                "{P} INSERT DATA {{ :pun a owl:DatatypeProperty . }}"
            ))
            .unwrap();
            let conflict = assert_parity_with_fresh(&ds, &req(), el_only, "pun-data-property");
            assert_eq!(paths(), (diffs, scans + 1, remaps));
            assert_eq!(conflict.classification.stats.unmapped, 1);
            let triple = &conflict.classification.unmapped.triples[0];
            assert_eq!(triple.predicate.as_str(), "http://ex.org/pun");
            let original = before.opened.ontology.map_assertion(triple).unwrap();
            assert!(matches!(
                original.kind,
                sparkles_owl::AxiomKind::ObjectPropertyAssertion(..)
            ));
            assert_eq!(punned.opened.ontology.map_assertion(triple), Some(original));
            ds.update(&format!(
                "{P} DELETE DATA {{ :ind1 :pun :ind2 . :pun a owl:NamedIndividual, owl:DatatypeProperty . }}"
            ))
            .unwrap();
            let _ = assert_parity_with_fresh(&ds, &req(), el_only, "pun-cleanup");
        }
    }
}

#[test]
fn kept_assertions_randomized_oracle_sequence_matches_fresh() {
    let base = "
        :C0 a owl:Class . :C1 a owl:Class . :C2 a owl:Class . :C3 a owl:Class .
        :C4 a owl:Class . :C5 a owl:Class . :C6 a owl:Class . :C7 a owl:Class .
        :r0 a owl:ObjectProperty . :r1 a owl:ObjectProperty .
        :r0 rdfs:subPropertyOf :r1 .
        :dp a owl:DatatypeProperty , owl:FunctionalProperty .
        :C0 owl:disjointWith :C1 .
        :C4 owl:equivalentClass [ a owl:Restriction ; owl:onProperty :r1 ; owl:someValuesFrom :C2 ] .
        :C5 owl:equivalentClass [ a owl:Class ; owl:oneOf ( :i0 ) ] .
        :i0 a owl:NamedIndividual . :i1 a owl:NamedIndividual .
        :i2 a owl:NamedIndividual . :i3 a owl:NamedIndividual .
    ";
    for el_only in [false, true] {
        let (_dir, ds) = persistent(base);
        let _ = assert_parity_with_fresh(&ds, &req(), el_only, "rand-init");
        let mut seed: u64 = if el_only { 0x590E_1001 } else { 0x590D_EFA0 };
        let mut next = || -> usize {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 33) as usize
        };
        let mut live_triples: Vec<String> = Vec::new();
        for step in 0..36 {
            let op = next() % 8;
            let query = match op {
                0 => {
                    let i = next() % 4;
                    let c = next() % 8;
                    let t = format!(":i{i} a :C{c} .");
                    live_triples.push(t.clone());
                    format!("{P} INSERT DATA {{ {t} }}")
                }
                1 => {
                    let i = next() % 4;
                    let j = next() % 4;
                    let r = next() % 2;
                    let t = format!(":i{i} :r{r} :i{j} .");
                    live_triples.push(t.clone());
                    format!("{P} INSERT DATA {{ {t} }}")
                }
                2 => {
                    let i = next() % 4;
                    let j = next() % 4;
                    let t = format!(":i{i} owl:sameAs :i{j} .");
                    live_triples.push(t.clone());
                    format!("{P} INSERT DATA {{ {t} }}")
                }
                3 => {
                    let i = next() % 4;
                    let j = next() % 4;
                    let t = format!(":i{i} owl:differentFrom :i{j} .");
                    live_triples.push(t.clone());
                    format!("{P} INSERT DATA {{ {t} }}")
                }
                4 => {
                    let i = next() % 4;
                    let v = next() % 3;
                    let t = format!(":i{i} :dp \"{v}\"^^xsd:integer .");
                    live_triples.push(t.clone());
                    format!("{P} INSERT DATA {{ {t} }}")
                }
                5 => {
                    let a = next() % 8;
                    let b = next() % 8;
                    let t = format!(":C{a} rdfs:subClassOf :C{b} .");
                    live_triples.push(t.clone());
                    format!("{P} INSERT DATA {{ {t} }}")
                }
                _ if !live_triples.is_empty() => {
                    let idx = next() % live_triples.len();
                    let t = live_triples.swap_remove(idx);
                    format!("{P} DELETE DATA {{ {t} }}")
                }
                _ => {
                    let i = next() % 4;
                    let c = next() % 8;
                    let t = format!(":i{i} a :C{c} .");
                    live_triples.push(t.clone());
                    format!("{P} INSERT DATA {{ {t} }}")
                }
            };
            ds.update(&query).unwrap();
            let _ = assert_parity_with_fresh(&ds, &req(), el_only, &format!("rand-step-{step}"));
        }
    }
}

#[test]
fn four_slot_isolation_lru_eviction_and_kept_reads() {
    let ds = ds("
        :A a owl:Class . :B a owl:Class . :C a owl:Class . :D a owl:Class .
        :r a owl:ObjectProperty .
        :A rdfs:subClassOf [ a owl:Restriction ; owl:onProperty :r ; owl:someValuesFrom :B ] ,
                           [ a owl:Restriction ; owl:onProperty :r ; owl:allValuesFrom :C ] .
        :BC owl:equivalentClass [ a owl:Class ; owl:intersectionOf ( :B :C ) ] .
        [ a owl:Restriction ; owl:onProperty :r ; owl:someValuesFrom :BC ] rdfs:subClassOf :D .
        :x a :A .
    ");
    let a = Class::new("http://ex.org/A");
    let d = Class::new("http://ex.org/D");

    let mut ids = Vec::new();
    for (assertions, el_only) in [(false, false), (false, true), (true, false), (true, true)] {
        let c = ds
            .ontology()
            .classify(
                &req(),
                &ClassifyRequest {
                    assertions,
                    el_only,
                    threads: 1,
                    ..Default::default()
                },
                &opts(),
            )
            .unwrap();
        assert!(c.retained);
        assert!(!c.reused);
        assert_eq!(c.publication.source.assertions, assertions);
        assert_eq!(c.publication.source.el_only, el_only);
        assert_eq!(c.classification.taxonomy.is_subclass(&a, &d), !el_only);
        assert_eq!(c.complete(), assertions && !el_only);
        ids.push(((assertions, el_only), c.publication.id));
    }

    // All 4 slots are simultaneously live and serve their own exact publication.
    for &((assertions, el_only), id) in &ids {
        let again = ds
            .ontology()
            .classify(
                &req(),
                &ClassifyRequest {
                    assertions,
                    el_only,
                    threads: 1,
                    ..Default::default()
                },
                &opts(),
            )
            .unwrap();
        assert!(again.reused);
        assert_eq!(again.publication.id, id);

        let kr = read(
            &ds,
            &req(),
            &KeptQuery {
                assertions,
                el_only,
                ..Default::default()
            },
        );
        assert_eq!(kr.status, Status::Available);
        assert_eq!(kr.result.as_ref().unwrap().result_id, id);
        assert_eq!(kr.result.as_ref().unwrap().assertions, assertions);
        assert_eq!(kr.result.as_ref().unwrap().el_only, el_only);

        // Kept entity and kept axioms selectors also support assertions=true.
        let mut keq = KeptEntityQuery::new("http://ex.org/A");
        keq.assertions = assertions;
        keq.el_only = el_only;
        let ke = ds.ontology().kept_entity(&req(), &keq, &opts()).unwrap();
        assert_eq!(ke.read.status, Status::Available);
        assert_eq!(ke.read.result.as_ref().unwrap().result_id, id);

        let ka = ds
            .ontology()
            .kept_axioms(
                &req(),
                &KeptAxiomQuery {
                    assertions,
                    el_only,
                    ..Default::default()
                },
                &opts(),
            )
            .unwrap();
        assert_eq!(ka.read.status, Status::Available);
        assert_eq!(ka.read.result.as_ref().unwrap().result_id, id);
    }

    // Cross-slot resultId pin (assertions=false vs assertions=true) is refused as resultChanged.
    let cross = read(
        &ds,
        &req(),
        &KeptQuery {
            assertions: true,
            el_only: false,
            result_id: Some(ids[0].1),
            ..Default::default()
        },
    );
    assert_eq!(cross.status, Status::Mismatch);
    assert_eq!(cross.reason, Some("resultChanged"));

    // Active flight on assertions=true does not mark assertions=false as Running.
    ds.update(&format!("{P} INSERT DATA {{ :y a :B . }}"))
        .unwrap();
    let h = ds.ontology();
    let opened = h.open(&req(), &opts()).unwrap();
    h.with_kept(
        crate::handles::ontology::classify::KeptFlightRequest {
            opened: &opened,
            req: &req(),
            assertions: true,
            el_only: false,
            opts: &opts(),
            kind: "classify",
        },
        |_e| {
            let abox_status = read(
                &ds,
                &req(),
                &KeptQuery {
                    assertions: true,
                    ..Default::default()
                },
            );
            assert_eq!(abox_status.status, Status::Running);
            let tbox_status = read(&ds, &req(), &KeptQuery::default());
            assert_eq!(tbox_status.status, Status::Mismatch);
            assert!(tbox_status.activity.is_none());
            Ok(((), true))
        },
    )
    .unwrap();

    // LRU eviction under combined cap: evicts oldest slot(s) while keeping total <= cap.
    struct CapRestore(usize);
    impl Drop for CapRestore {
        fn drop(&mut self) {
            TEST_RETENTION_CAP.with(|c| c.set(self.0));
        }
    }
    let bytes_of = |a: bool, e: bool| {
        ds.state()
            .classify_cache
            .lock()
            .slot(a, e)
            .entry
            .as_ref()
            .map_or(0, |en| en.retained_bytes)
    };
    // Warm all 4 slots in known order: (false,false), (false,true), (true,false), (true,true).
    for (a, e) in [(false, false), (false, true), (true, false), (true, true)] {
        ds.ontology()
            .classify(
                &req(),
                &ClassifyRequest {
                    assertions: a,
                    el_only: e,
                    threads: 1,
                    ..Default::default()
                },
                &opts(),
            )
            .unwrap();
    }
    let b0 = bytes_of(false, false);
    let b1 = bytes_of(false, true);
    let b2 = bytes_of(true, false);
    let b3 = bytes_of(true, true);
    assert!(b0 > 0 && b1 > 0 && b2 > 0 && b3 > 0);
    // Cap allows 2 slots (b2 + b3) but not 3 or 4.
    let cap = b2 + b3 + b0.min(b1) / 2;
    {
        let _restore = CapRestore(TEST_RETENTION_CAP.with(|c| c.replace(cap)));
        ds.update(&format!("{P} INSERT DATA {{ :z a :C . }}"))
            .unwrap();
        let kept = ds
            .ontology()
            .classify(
                &req(),
                &ClassifyRequest {
                    assertions: true,
                    el_only: true,
                    threads: 1,
                    ..Default::default()
                },
                &opts(),
            )
            .unwrap();
        assert!(kept.retained);
        let total: usize = [(false, false), (false, true), (true, false), (true, true)]
            .into_iter()
            .map(|(a, e)| bytes_of(a, e))
            .sum();
        assert!(total <= cap, "total retained {total} exceeded cap {cap}");
        assert!(
            result_slot(&ds, false, false).is_none(),
            "oldest slot (false, false) must be evicted first"
        );
        assert!(
            result_slot(&ds, true, true).is_some(),
            "newly written slot (true, true) must survive"
        );
    }
}

#[test]
fn multigraph_imports_branches_pinned_and_restricted_scopes_with_kept_assertions() {
    // 1. Multi-graph duplicate assertion count: removing from one graph keeps it until removed from both.
    let (_dir, ds) = persistent("");
    ds.update(&format!(
        "{P} INSERT DATA {{
            GRAPH <urn:g1> {{ :A a owl:Class . :B a owl:Class . :A owl:disjointWith :B . :x a :A , :B . }}
            GRAPH <urn:g2> {{ :x a :B . }}
        }}"
    ))
    .unwrap();
    let multi = OntologyRequest {
        graphs: vec![
            GraphRef::Named("urn:g1".into()),
            GraphRef::Named("urn:g2".into()),
        ],
        imports: ImportMode::None,
        ..req()
    };
    let c1 = assert_parity_with_fresh(&ds, &multi, false, "multi-both");
    assert!(!c1.classification.consistent);
    ds.update(&format!(
        "{P} DELETE DATA {{ GRAPH <urn:g1> {{ :x a :B . }} }}"
    ))
    .unwrap();
    let c2 = assert_parity_with_fresh(&ds, &multi, false, "multi-one-left");
    assert!(!c2.classification.consistent);
    ds.update(&format!(
        "{P} DELETE DATA {{ GRAPH <urn:g2> {{ :x a :B . }} }}"
    ))
    .unwrap();
    let c3 = assert_parity_with_fresh(&ds, &multi, false, "multi-none-left");
    assert!(c3.classification.consistent);

    // 2. Dynamic owl:imports addition/removal changes resolved graphs and stays exact.
    let imp_req = OntologyRequest {
        graphs: vec![GraphRef::Named("urn:g1".into())],
        imports: ImportMode::Dataset,
        ..req()
    };
    ds.update(&format!(
        "{P} INSERT DATA {{ GRAPH <urn:g2> {{ :x a :B . }} }}"
    ))
    .unwrap();
    let before_imp = assert_parity_with_fresh(&ds, &imp_req, false, "before-import");
    assert!(before_imp.classification.consistent);
    ds.update(&format!(
        "{P} INSERT DATA {{ GRAPH <urn:g1> {{ <urn:g1> a owl:Ontology ; owl:imports <urn:g2> . }} }}"
    ))
    .unwrap();
    let with_imp = assert_parity_with_fresh(&ds, &imp_req, false, "with-import");
    assert!(!with_imp.classification.consistent);
    ds.update(&format!(
        "{P} DELETE DATA {{ GRAPH <urn:g1> {{ <urn:g1> owl:imports <urn:g2> . }} }}"
    ))
    .unwrap();
    let after_imp = assert_parity_with_fresh(&ds, &imp_req, false, "after-import");
    assert!(after_imp.classification.consistent);

    // 3. Pinned older commit reuses its exact publication and does not evict head's kept slot.
    let head_before = ds.store().snapshot();
    let head_pub = assert_parity_with_fresh(&ds, &imp_req, false, "head-before-pin");
    ds.update(&format!(
        "{P} INSERT DATA {{ GRAPH <urn:g1> {{ :x a :B . }} }}"
    ))
    .unwrap();
    let head_after = assert_parity_with_fresh(&ds, &imp_req, false, "head-after-pin");
    assert!(!head_after.classification.consistent);
    let pinned = ds.ontology().at_snapshot(head_before);
    let pinned_res = pinned
        .classify(
            &imp_req,
            &ClassifyRequest {
                assertions: true,
                threads: 1,
                ..Default::default()
            },
            &opts(),
        )
        .unwrap();
    assert!(pinned_res.classification.consistent);
    assert!(!pinned_res.retained);
    assert_ne!(pinned_res.publication.id, head_pub.publication.id);
    // Head's kept slot must still be head_after!
    let live_kept = read(
        &ds,
        &imp_req,
        &KeptQuery {
            assertions: true,
            ..Default::default()
        },
    );
    assert_eq!(live_kept.status, Status::Available);
    assert_eq!(
        live_kept.result.unwrap().result_id,
        head_after.publication.id
    );

    // 4. Restricted graph view never reads or clobbers shared assertions slot.
    let restricted = QueryOptions {
        graphs: Some(Arc::new(GraphAccess::graphs(
            Graphs::Only(GraphRule::new(["urn:g1"], &[])),
            Graphs::All,
        ))),
        ..opts()
    };
    let scoped = ds
        .ontology()
        .classify(
            &imp_req,
            &ClassifyRequest {
                assertions: true,
                threads: 1,
                ..Default::default()
            },
            &restricted,
        )
        .unwrap();
    assert!(!scoped.retained);
    assert!(!scoped.reused);
    assert_eq!(
        read(
            &ds,
            &imp_req,
            &KeptQuery {
                assertions: true,
                ..Default::default()
            }
        )
        .result
        .unwrap()
        .result_id,
        head_after.publication.id
    );

    // 5. Branch isolation: separate branches maintain independent kept assertions slots.
    ds.create_branch("b1", &BranchOptions::default()).unwrap();
    ds.create_branch("b2", &BranchOptions::default()).unwrap();
    let b1 = ds.branch("b1").unwrap();
    let b2 = ds.branch("b2").unwrap();
    b1.update(&format!(
        "{P} DELETE DATA {{ GRAPH <urn:g1> {{ :x a :B . }} }}"
    ))
    .unwrap();
    let r1 = assert_parity_with_fresh(&b1, &imp_req, false, "branch-b1");
    let r2 = assert_parity_with_fresh(&b2, &imp_req, false, "branch-b2");
    assert!(r1.classification.consistent);
    assert!(!r2.classification.consistent);
    assert_ne!(
        r1.publication.source.input_fingerprint,
        r2.publication.source.input_fingerprint
    );
}

#[test]
fn kept_assertions_pool_accounting_preserves_credit_and_releases_cleanly() {
    let pool = QueryPool::with_retained_capacity(128 << 20, 128 << 20).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::from_store_with(
        Store::open(&dir.path().join("db"), Default::default()).unwrap(),
        DatasetOptions {
            pool: Some(pool.clone()),
            ..Default::default()
        },
    );
    let mut body = String::from(":Top a owl:Class . :r a owl:ObjectProperty . ");
    for i in 0..120 {
        body.push_str(&format!(
            ":C{i} a owl:Class ; rdfs:subClassOf :Top . :x{i} a :C{i} . "
        ));
    }
    ds.update(&format!("{P} INSERT DATA {{ {body} }}")).unwrap();

    let c = ClassifyRequest {
        assertions: true,
        threads: 1,
        ..Default::default()
    };
    let first = ds.ontology().classify(&req(), &c, &opts()).unwrap();
    assert!(first.retained);
    assert!(first.complete());

    // Edit assertions incrementally and check exact credit invariant.
    ds.update(&format!(
        "{P} INSERT DATA {{ :x999 a :C0 . }} ; DELETE DATA {{ :x1 a :C1 . }}"
    ))
    .unwrap();
    let second = ds.ontology().classify(&req(), &c, &opts()).unwrap();
    assert!(second.retained);
    assert!(second.complete());

    let (reused_credit, aux_bytes, sat_bytes) = {
        let cache = ds.state().classify_cache.lock();
        let entry = cache.slot(true, false).entry.as_ref().unwrap();
        let sat = second.classification.stats.memory
            - second.classification.stats.taxonomy_memory
            - second.classification.incomplete_bytes();
        (entry.reused_credit() as usize, entry_aux_bytes(entry), sat)
    };
    assert_eq!(reused_credit, sat_bytes);
    assert!(aux_bytes > size_of::<classify::CacheEntry>());
    assert!(pool.domain_stats().retained_reserved >= (sat_bytes + aux_bytes) as u64);

    // Drop caller handles + evict cache + clear ontology cache => retained_reserved == 0!
    drop((first, second));
    let retired = {
        let mut cache = ds.state().classify_cache.lock();
        std::mem::take(cache.slot_mut(true, false))
    };
    drop(retired);
    let ontologies = std::mem::take(&mut *ds.state().ontology_cache.lock());
    drop(ontologies);
    assert_eq!(pool.domain_stats().retained_reserved, 0);
}

#[test]
fn kept_assertions_refusal_cancel_and_deadline_before_mutation_preserve_old_entry() {
    let (_dir, ds) = persistent(":A a owl:Class . :B a owl:Class . :x a :A .");
    let c = ClassifyRequest {
        assertions: true,
        threads: 1,
        ..Default::default()
    };
    let first = ds.ontology().classify(&req(), &c, &opts()).unwrap();
    assert!(first.retained);

    ds.update(&format!("{P} INSERT DATA {{ :y a :B . }}"))
        .unwrap();

    // 1. Pre-cancelled request preserves old kept entry & publication.
    let cancel = Arc::new(AtomicBool::new(true));
    let err = ds
        .ontology()
        .classify(
            &req(),
            &c,
            &QueryOptions {
                cancel: Some(cancel),
                ..opts()
            },
        )
        .err()
        .unwrap();
    assert!(matches!(err, Error::Cancelled));
    assert_eq!(
        result_slot(&ds, true, false).unwrap().id,
        first.publication.id
    );

    // 2. Expired deadline preserves old kept entry & publication.
    let err = ds
        .ontology()
        .classify(
            &req(),
            &c,
            &QueryOptions {
                deadline: Some(Instant::now() - Duration::from_secs(1)),
                ..opts()
            },
        )
        .err()
        .unwrap();
    assert!(matches!(err, Error::Timeout));
    assert_eq!(
        result_slot(&ds, true, false).unwrap().id,
        first.publication.id
    );

    // 3. Thread admission refusal preserves old kept entry & publication.
    REFUSE_ADMISSION.with(|f| f.set(true));
    let err = ds.ontology().classify(&req(), &c, &opts()).err().unwrap();
    assert!(matches!(err, Error::Timeout));
    assert_eq!(
        result_slot(&ds, true, false).unwrap().id,
        first.publication.id
    );

    // 4. Waiting behind an active flight on (true, false) honors cancellation.
    let h = ds.ontology();
    let o = h.open(&req(), &opts()).unwrap();
    let held_lock = ds.state().classify_flight.lock();
    let (tx, rx) = mpsc::channel();
    let wait_cancel = Arc::new(AtomicBool::new(false));
    std::thread::scope(|scope| {
        let flag = wait_cancel.clone();
        let worker = scope.spawn(move || {
            classify::FLIGHT_WAIT_NOTIFY.with(|n| *n.borrow_mut() = Some(tx));
            let options = QueryOptions {
                cancel: Some(flag),
                ..opts()
            };
            h.with_kept(
                crate::handles::ontology::classify::KeptFlightRequest {
                    opened: &o,
                    req: &req(),
                    assertions: true,
                    el_only: false,
                    opts: &options,
                    kind: "classify",
                },
                |_| Ok(((), true)),
            )
        });
        assert!(rx.recv_timeout(Duration::from_secs(5)).is_ok());
        wait_cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(matches!(worker.join().unwrap(), Err(Error::Cancelled)));
    });
    drop(held_lock);
    assert_eq!(
        result_slot(&ds, true, false).unwrap().id,
        first.publication.id
    );

    // 5. Tight per-query memory budget refusal during assertion preparation preserves old entry.
    let mut bulk = String::new();
    for i in 0..80 {
        bulk.push_str(&format!(":bulk_{i} a :A . "));
    }
    ds.update(&format!("{P} INSERT DATA {{ {bulk} }}")).unwrap();
    let tight = QueryOptions {
        max_memory_bytes: Some(128),
        ..opts()
    };
    let err = ds.ontology().classify(&req(), &c, &tight).err().unwrap();
    assert!(
        matches!(err, crate::Error::BudgetExceeded(_)),
        "expected BudgetExceeded on tight memory budget, got {err:?}"
    );
    assert_eq!(
        result_slot(&ds, true, false).unwrap().id,
        first.publication.id
    );

    // 6. Subsequent normal classification succeeds and updates cleanly.
    let next = assert_parity_with_fresh(&ds, &req(), false, "after-preserved-errors");
    assert!(next.retained);
    assert_ne!(next.publication.id, first.publication.id);
}

#[test]
fn kept_assertions_unmapped_strict_and_dl_query_interleaving() {
    let (_dir, ds) = persistent(
        "
        :A a owl:Class . :B a owl:Class . :C a owl:Class .
        :r a owl:ObjectProperty .
        :A rdfs:subClassOf :B .
        :C owl:equivalentClass [ a owl:Restriction ; owl:onProperty :r ; owl:someValuesFrom :B ] .
        :x a :A . :y :r :x . :z a owl:NamedIndividual .
    ",
    );
    let strict_req = OntologyRequest {
        mode: sparkles_owl::read::Mode::Strict,
        ..req()
    };

    // 1. Clean strict run succeeds and is kept.
    let c1 = ds
        .ontology()
        .classify(
            &strict_req,
            &ClassifyRequest {
                assertions: true,
                strict: true,
                threads: 1,
                ..Default::default()
            },
            &opts(),
        )
        .unwrap();
    assert!(c1.complete() && c1.retained);

    // 2. Adding an unmapped assertion triple (undeclared predicate in strict mode) makes
    //    kept answer incomplete and strict mode refuse.
    ds.update(&format!("{P} INSERT DATA {{ :x :unknownPred :y . }}"))
        .unwrap();
    let c2 = assert_parity_with_fresh(&ds, &strict_req, false, "unmapped-added");
    assert!(!c2.classification.complete);
    assert_eq!(c2.classification.consistency, Consistency::Unknown);
    assert!(c2.classification.stats.unmapped > 0);
    assert!(
        ds.ontology()
            .classify(
                &strict_req,
                &ClassifyRequest {
                    assertions: true,
                    strict: true,
                    threads: 1,
                    ..Default::default()
                },
                &opts(),
            )
            .is_err()
    );

    // 3. Removing the unmapped triple restores completeness and strict success.
    ds.update(&format!("{P} DELETE DATA {{ :x :unknownPred :y . }}"))
        .unwrap();
    let c3 = assert_parity_with_fresh(&ds, &strict_req, false, "unmapped-removed");
    assert!(c3.complete());
    assert_eq!(c3.classification.stats.unmapped, 0);
    assert!(
        ds.ontology()
            .classify(
                &strict_req,
                &ClassifyRequest {
                    assertions: true,
                    strict: true,
                    threads: 1,
                    ..Default::default()
                },
                &opts(),
            )
            .is_ok()
    );

    // 4. Interleave classify(assertions: true) -> dl_query(instances: true) -> edit -> classify!
    ds.update(&format!(
        "{P} PREFIX swrl: <http://www.w3.org/2003/11/swrl#> INSERT DATA {{ :var a swrl:Variable . }}"
    ))
    .unwrap();
    let _warm = assert_parity_with_fresh(&ds, &req(), false, "dlq-warm");
    let mut dlq = DlQueryRequest::new(ClassExpression::Class(Class::new("http://ex.org/C")));
    dlq.reasoning = DlReasoning::El;
    dlq.answers = DlAnswers {
        instances: true,
        ..DlAnswers::none()
    };
    let mut top = dlq.clone();
    top.expression = ClassExpression::Class(Class::thing());
    let check_instances = |q: &DlQueryRequest, expected: &[&str]| {
        let h = ds.ontology();
        let request = req();
        let kept = h.dl_query(&request, q, &opts()).unwrap();
        let fresh = h
            .dl_query(
                &request,
                q,
                &QueryOptions {
                    no_cache: true,
                    ..opts()
                },
            )
            .unwrap();
        assert!(kept.incremental);
        assert!(!fresh.incremental);
        assert_eq!(kept.instances, fresh.instances);
        assert_eq!(kept.consistent, fresh.consistent);
        assert_eq!(kept.satisfiable, fresh.satisfiable);
        assert_eq!(kept.reasoning, fresh.reasoning);
        let expected = expected
            .iter()
            .map(|name| Individual::named(format!("http://ex.org/{name}")))
            .collect();
        assert_eq!(kept.instances, Some(expected));
    };
    check_instances(&dlq, &["y"]);
    check_instances(&top, &["x", "y", "z"]);
    // Kept publication at this commit survives the DL query!
    assert_eq!(
        read(
            &ds,
            &req(),
            &KeptQuery {
                assertions: true,
                ..Default::default()
            }
        )
        .status,
        Status::Available
    );
    // Add another instance via assertion edit, verify both dl_query and classify match fresh.
    ds.update(&format!("{P} INSERT DATA {{ :z :r :x . :w a :A . }}"))
        .unwrap();
    check_instances(&dlq, &["y", "z"]);
    check_instances(&top, &["w", "x", "y", "z"]);
    let _after = assert_parity_with_fresh(&ds, &req(), false, "after-dlq-edit");
}

#[test]
fn ontology_edit_and_write_taxonomy_do_not_deadlock_with_cached_prior_commit() {
    let (_dir, ds) =
        persistent(":A a owl:Class . :B a owl:Class . :A rdfs:subClassOf :B . :x a :A .");
    // Populate `ontology_cache` at the initial commit.
    let c0 = ds
        .ontology()
        .classify(
            &req(),
            &ClassifyRequest {
                assertions: true,
                threads: 1,
                ..Default::default()
            },
            &opts(),
        )
        .unwrap();
    assert!(c0.retained);

    // Advance the dataset by an assertion edit so `ontology_cache` holds a prior commit,
    // then run an ontology edit (which calls `open_at_in_txn` under the writer lock).
    ds.update(&format!("{P} INSERT DATA {{ :y a :A . }}"))
        .unwrap();
    let edit = crate::handles::ontology::EditRequest {
        add: vec![sparkles_owl::Axiom::declaration(
            sparkles_owl::Entity::Class(Class::new("http://ex.org/D")),
        )],
        ..Default::default()
    };
    let receipt = ds.ontology().edit(&req(), &edit, &opts()).unwrap();
    assert!(receipt.added > 0);

    // Classify with `target: Some(...)` so `write_taxonomy` runs `open_at_in_txn` in its
    // `before_commit` hook while `ontology_cache` holds a prior commit.
    let written = ds
        .ontology()
        .classify(
            &req(),
            &ClassifyRequest {
                assertions: true,
                threads: 1,
                target: Some(GraphRef::Named("urn:tax".into())),
                ..Default::default()
            },
            &opts(),
        )
        .unwrap();
    assert!(written.retained);
    assert!(written.written.is_some());
}

#[test]
fn try_diff_assertions_delta_map_refusal_does_not_deadlock_flight() {
    let (_dir, ds) = persistent(":A a owl:Class . :x0 a :A .");
    let c = ClassifyRequest {
        assertions: true,
        threads: 1,
        ..Default::default()
    };
    let first = ds.ontology().classify(&req(), &c, &opts()).unwrap();
    assert!(first.retained);

    // Commit N+1: add 130 short ClassAssertions so each `triple_of_admitted` takes
    // only ~1 KiB while `net`'s 112 -> 224 hashbrown resize jumps by ~9-18 KiB in a
    // single `work.lock().grow` call inside `try_diff_assertions`.
    let mut insert = String::new();
    for i in 1..=130 {
        insert.push_str(&format!(":x{i} a :A . "));
    }
    ds.update(&format!("{P} INSERT DATA {{ {insert} }}"))
        .unwrap();
    // Pre-warm `ontology_cache` at commit N+1 so `open_at` hits with `request_bytes == 0`.
    let _ = ds.ontology().open(&req(), &opts()).unwrap();

    // Sweep a narrow range of tight budgets right across the 112 -> 224 `net` resize
    // boundary so at least one call refuses specifically on the delta-map `grow` branch
    // rather than inside `triple_of_admitted`.
    let (tx, rx) = mpsc::channel();
    let ds_bg = ds.clone();
    std::thread::spawn(move || {
        for kb in [28u64, 34, 40, 46] {
            let tight = QueryOptions {
                max_memory_bytes: Some(kb * 1024),
                ..opts()
            };
            let res = ds_bg.ontology().classify(
                &req(),
                &ClassifyRequest {
                    assertions: true,
                    threads: 1,
                    ..Default::default()
                },
                &tight,
            );
            let err = res
                .err()
                .expect("tight budget must refuse delta-map growth");
            assert!(
                matches!(
                    err,
                    Error::BudgetExceeded(ref b) if b.kind == crate::error::BudgetKind::Memory
                ),
                "expected Memory BudgetExceeded at {kb} KiB, got {err:?}"
            );
        }
        let _ = tx.send(());
    });
    rx.recv_timeout(Duration::from_secs(10))
        .expect("delta-map memory refusal must not deadlock classify_flight");
    assert_eq!(
        result_slot(&ds, true, false).unwrap().id,
        first.publication.id,
        "prior committed result must survive pre-mutation refusal"
    );
    // Flight lock must be free for the next classification.
    let next = assert_parity_with_fresh(&ds, &req(), false, "after-delta-map-refusal");
    assert!(next.retained);
    assert_ne!(next.publication.id, first.publication.id);
}

#[test]
fn try_diff_assertions_retained_map_refusal_does_not_deadlock_flight() {
    let mut init = String::from(":A a owl:Class . ");
    // 896 distinct assertions fill a 1024-bucket hashbrown table to capacity (1024 * 7 / 8 = 896),
    // so inserting 2 new assertions forces `prev.axioms` to resize to 2048 buckets (~144 KiB).
    for i in 0..896 {
        init.push_str(&format!(":x{i} a :A . "));
    }
    let (_dir, ds) = persistent(&init);
    let c = ClassifyRequest {
        assertions: true,
        threads: 1,
        ..Default::default()
    };
    let first = ds.ontology().classify(&req(), &c, &opts()).unwrap();
    assert!(first.retained);

    ds.update(&format!(
        "{P} INSERT DATA {{ :x_new1 a :A . :x_new2 a :A . }}"
    ))
    .unwrap();
    let _ = ds.ontology().open(&req(), &opts()).unwrap();

    let (tx, rx) = mpsc::channel();
    let ds_bg = ds.clone();
    std::thread::spawn(move || {
        // 32 KiB easily fits `id_changes` + 2 decoded triples + 2-entry `net`,
        // then refuses specifically at the retained-map growth check.
        let tight = QueryOptions {
            max_memory_bytes: Some(32 * 1024),
            ..opts()
        };
        let res = ds_bg.ontology().classify(
            &req(),
            &ClassifyRequest {
                assertions: true,
                threads: 1,
                ..Default::default()
            },
            &tight,
        );
        let _ = tx.send(res.map(|_| ()));
    });
    let outcome = rx
        .recv_timeout(Duration::from_secs(10))
        .expect("retained-map memory refusal must not deadlock classify_flight");
    let err = outcome.expect_err("tight budget must refuse retained-map growth");
    assert!(
        matches!(
            err,
            Error::BudgetExceeded(ref b) if b.kind == crate::error::BudgetKind::Memory
        ),
        "expected Memory BudgetExceeded, got {err:?}"
    );
    assert_eq!(
        result_slot(&ds, true, false).unwrap().id,
        first.publication.id,
        "prior committed result must survive retained-map refusal"
    );
    let next = assert_parity_with_fresh(&ds, &req(), false, "after-retained-map-refusal");
    assert!(next.retained);
    assert_ne!(next.publication.id, first.publication.id);
}

#[test]
fn wal_reuse_does_not_deadlock_when_caller_holds_write_txn() {
    let (_dir, ds) =
        persistent(":A a owl:Class . :B a owl:Class . :A rdfs:subClassOf :B . :x a :A .");
    let c = ClassifyRequest {
        assertions: true,
        threads: 1,
        ..Default::default()
    };
    let first = ds.ontology().classify(&req(), &c, &opts()).unwrap();
    assert!(first.retained);
    let sidecar = SlotKey::new(true, false).path_in(ds.store().root().unwrap());
    let first_bytes = std::fs::read(&sidecar).unwrap();

    // Advance by an assertion-only commit so both `ontology_cache` and `classify_cache`
    // hold commit N while head is commit N+1.
    ds.update(&format!("{P} INSERT DATA {{ :y a :A . }}"))
        .unwrap();

    let (tx, rx) = mpsc::channel();
    let ds_bg = ds.clone();
    std::thread::spawn(move || {
        let txn = ds_bg.store().write();
        let base = txn.base().clone();
        // Public `open_at` on a cache miss while caller holds the writer lock.
        let opened = ds_bg.ontology().open_at(&base, &req(), &opts()).unwrap();
        assert_eq!(opened.snapshot.commit, base.commit);
        // Pinned classify at head (which takes `try_diff_assertions`) while caller holds writer.
        let cl = ds_bg
            .ontology()
            .at_snapshot(base)
            .classify(&req(), &c, &opts())
            .unwrap();
        assert_eq!(cl.publication.source.commit, opened.snapshot.commit);
        assert!(cl.classification.complete);
        assert!(!cl.retained, "the writer pin must be available to publish");
        drop(txn);
        // `edit_from_head` callback calling public `open_at` on the writer head after an
        // assertion-only commit must also not deadlock.
        ds_bg
            .update(&format!("{P} INSERT DATA {{ :z a :A . }}"))
            .unwrap();
        let (outcome, ()) = ds_bg
            .ontology()
            .edit_from_head(
                &req(),
                None,
                None,
                &opts(),
                |head, r| {
                    let opened = ds_bg.ontology().open_at(head, r, &opts()).unwrap();
                    assert_eq!(opened.snapshot.commit, head.commit);
                },
                |_o| Ok::<_, Error>((crate::handles::ontology::EditRequest::default(), ())),
            )
            .ok()
            .expect("edit_from_head callback open_at must succeed");
        let _ = outcome;
        let _ = tx.send(());
    });
    rx.recv_timeout(Duration::from_secs(10))
        .expect("public open_at and classify on txn.base() must not deadlock on writer lock");
    assert_eq!(std::fs::read(sidecar).unwrap(), first_bytes);
}

#[test]
fn wal_reuse_honors_cancellation_and_deadline_while_writer_held() {
    let (_dir, ds) =
        persistent(":A a owl:Class . :B a owl:Class . :A rdfs:subClassOf :B . :x a :A .");
    let c = ClassifyRequest {
        assertions: true,
        threads: 1,
        ..Default::default()
    };
    let first = ds.ontology().classify(&req(), &c, &opts()).unwrap();
    assert!(first.retained);

    ds.update(&format!("{P} INSERT DATA {{ :y a :A . }}"))
        .unwrap();
    let snap = ds.store().snapshot();

    let (locked_tx, locked_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let ds_writer = ds.clone();
    let writer = std::thread::spawn(move || {
        let txn = ds_writer.store().write();
        let _ = locked_tx.send(());
        let _ = release_rx.recv_timeout(Duration::from_secs(15));
        drop(txn);
    });
    locked_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("writer acquired lock");

    // 1. Reader with `opts.cancellation` set (leaving `opts.cancel` None) must not hang.
    let (r1_tx, r1_rx) = mpsc::channel();
    let (ds1, snap1) = (ds.clone(), snap.clone());
    std::thread::spawn(move || {
        let flag = Arc::new(AtomicBool::new(true));
        let cancel_opts = QueryOptions {
            cancellation: Some(crate::task::Cancellation::from_flags([flag])),
            ..opts()
        };
        let res = ds1.ontology().open_at(&snap1, &req(), &cancel_opts);
        let _ = r1_tx.send(res.map(|_| ()));
    });
    let r1 = r1_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("cancelled reader must not block on writer");
    assert!(matches!(r1, Err(Error::Cancelled)), "got {r1:?}");

    // 2. Reader with a short deadline (and normal reader) must not block on the held writer.
    let (r2_tx, r2_rx) = mpsc::channel();
    let (ds2, snap2) = (ds.clone(), snap.clone());
    std::thread::spawn(move || {
        let deadline_opts = QueryOptions {
            deadline: Some(Instant::now() + Duration::from_millis(500)),
            ..opts()
        };
        let res = ds2.ontology().open_at(&snap2, &req(), &deadline_opts);
        let _ = r2_tx.send(res.map(|_| ()));
    });
    let r2 = r2_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("snapshot reader with deadline must not block on held writer");
    assert!(
        r2.is_ok() || matches!(r2, Err(Error::Timeout)),
        "unexpected error: {r2:?}"
    );

    let _ = release_tx.send(());
    writer.join().unwrap();

    // 3. `Store::changed_ids_metered` directly honors `DiffOptions::cancellation`.
    let flag = Arc::new(AtomicBool::new(true));
    let diff_opts = crate::store::DiffOptions {
        cancellation: Some(crate::task::Cancellation::from_flags([flag])),
        ..Default::default()
    };
    let graph_ids = vec![crate::id::Id::DEFAULT_GRAPH];
    let diff_res = ds.store().changed_ids_metered(
        snap.commit.saturating_sub(1),
        &snap,
        &graph_ids,
        &diff_opts,
        None,
        &|_| {},
    );
    assert!(
        matches!(diff_res, Err(Error::Cancelled)),
        "changed_ids_metered must honor DiffOptions::cancellation, got {diff_res:?}"
    );
}

#[test]
fn wire_kept_classification_accepts_assertions_and_axioms_refuses_it() {
    use crate::handles::ontology::wire;
    use serde_json::json;

    let (_dir, ds) = persistent(":A a owl:Class . :B a owl:Class . :x a :A .");
    let first = ds
        .ontology()
        .classify(
            &req(),
            &ClassifyRequest {
                assertions: true,
                threads: 1,
                ..Default::default()
            },
            &opts(),
        )
        .unwrap();
    assert!(first.retained);

    // `wire::call` for `keptClassification` must accept `"assertions": true`.
    let body = wire::call(
        &ds,
        "keptClassification",
        &json!({"assertions": true}),
        &opts(),
    )
    .expect("wire::call keptClassification must accept assertions");
    assert_eq!(body["status"], "available");
    assert_eq!(body["result"]["assertions"], true);
    assert_eq!(body["result"]["resultId"], first.publication.id.to_string());

    // `wire::call_at` for `keptClassification` must also accept `"assertions": true`.
    let snap = ds.store().snapshot();
    let body_at = wire::call_at(
        &ds,
        snap,
        "keptClassification",
        &json!({"assertions": true, "part": "roots"}),
        &opts(),
    )
    .expect("wire::call_at keptClassification must accept assertions");
    assert_eq!(body_at["status"], "available");
    assert_eq!(body_at["result"]["assertions"], true);

    // Non-boolean `"assertions"` must be refused.
    let bad = wire::call(
        &ds,
        "keptClassification",
        &json!({"assertions": "true"}),
        &opts(),
    );
    assert!(matches!(bad, Err(Error::Invalid(_))), "got {bad:?}");

    // `axioms` with `classification: "kept"` and `assertions: true` must remain refused.
    let refused = wire::call(
        &ds,
        "axioms",
        &json!({"classification": "kept", "assertions": true}),
        &opts(),
    );
    assert!(matches!(refused, Err(Error::Invalid(_))), "got {refused:?}");
}

#[test]
fn incompatible_request_refusal_preserves_prior_slot() {
    let (_dir, ds) = persistent("");
    ds.update(&format!(
        "{P} INSERT DATA {{
            GRAPH <urn:ga> {{ :A a owl:Class . :x a :A . }}
            GRAPH <urn:gb> {{ :B a owl:Class . :y a :B . }}
        }}"
    ))
    .unwrap();
    let req_a = OntologyRequest {
        graphs: vec![GraphRef::Named("urn:ga".into())],
        ..req()
    };
    let req_b = OntologyRequest {
        graphs: vec![GraphRef::Named("urn:gb".into())],
        ..req()
    };
    let c = ClassifyRequest {
        assertions: true,
        threads: 1,
        ..Default::default()
    };

    let kept_a = ds.ontology().classify(&req_a, &c, &opts()).unwrap();
    assert!(kept_a.retained);
    let id_a = kept_a.publication.id;

    // Force pre-mutation thread-admission refusal for graph B in the same `(true, false)` slot.
    REFUSE_ADMISSION.with(|f| f.set(true));
    let err = ds.ontology().classify(&req_b, &c, &opts()).err().unwrap();
    assert!(matches!(err, Error::Timeout));

    // Graph A's original result ID must still be available in the slot!
    let r = read(
        &ds,
        &req_a,
        &KeptQuery {
            assertions: true,
            result_id: Some(id_a),
            ..Default::default()
        },
    );
    assert_eq!(
        r.status,
        Status::Available,
        "incompatible graph B refusal must not erase graph A's retained result"
    );
    assert_eq!(r.result.unwrap().result_id, id_a);
}

#[test]
fn kept_read_updates_lru_eviction_order() {
    struct CapRestore(usize);
    impl Drop for CapRestore {
        fn drop(&mut self) {
            TEST_RETENTION_CAP.with(|c| c.set(self.0));
        }
    }

    let (_dir, ds) = persistent(
        ":A a owl:Class . :B a owl:Class . :C a owl:Class . :A rdfs:subClassOf :B . :x a :A .",
    );
    let bytes_of = |a: bool, e: bool| -> usize {
        ds.state()
            .classify_cache
            .lock()
            .slot(a, e)
            .entry
            .as_ref()
            .map_or(0, |en| en.retained_bytes)
    };
    // Warm 3 slots in order: (false, false) oldest, (false, true) second, (true, false) newest.
    for (a, e) in [(false, false), (false, true), (true, false)] {
        ds.ontology()
            .classify(
                &req(),
                &ClassifyRequest {
                    assertions: a,
                    el_only: e,
                    threads: 1,
                    ..Default::default()
                },
                &opts(),
            )
            .unwrap();
    }
    let b0 = bytes_of(false, false);
    let b1 = bytes_of(false, true);
    let b2 = bytes_of(true, false);
    assert!(b0 > 0 && b1 > 0 && b2 > 0);

    // Measure (true, true) size on a fresh cache or estimate upper bound from (true, false),
    // then touch ONLY (false, false) via a read-only `kept_classification` call!
    let hit = read(
        &ds,
        &req(),
        &KeptQuery {
            assertions: false,
            el_only: false,
            ..Default::default()
        },
    );
    assert_eq!(hit.status, Status::Available);

    // Cap fits 3 slots (b0 + b2 + b3) but not all 4 (b0 + b1 + b2 + b3), where b3 <= b2.
    let cap = b0 + b2 + b2 + b1 / 2;
    {
        let _restore = CapRestore(TEST_RETENTION_CAP.with(|c| c.replace(cap)));
        let k3 = ds
            .ontology()
            .classify(
                &req(),
                &ClassifyRequest {
                    assertions: true,
                    el_only: true,
                    threads: 1,
                    ..Default::default()
                },
                &opts(),
            )
            .unwrap();
        assert!(k3.retained);
        assert!(
            result_slot(&ds, false, true).is_none(),
            "slot (false, true) should be evicted as LRU after kept read refreshed (false, false)"
        );
        assert!(
            result_slot(&ds, false, false).is_some(),
            "slot (false, false) must survive after kept read refreshed its recency"
        );
    }
}

#[test]
fn assertion_preparation_meters_terminology_probe_unmapped_and_full_resize() {
    // 1. Terminology probe must meter decoding a large literal on an `rdf:type` quad.
    let (_dir, ds) = persistent(":A a owl:Class . :x a :A .");
    let _ = ds.ontology().open(&req(), &opts()).unwrap();
    let huge = "L".repeat(16 * 1024);
    ds.update(&format!("{P} INSERT DATA {{ :x rdf:type \"{huge}\" . }}"))
        .unwrap();
    let snap = ds.store().snapshot();
    let tight = QueryOptions {
        max_memory_bytes: Some(8 * 1024),
        ..opts()
    };
    let err = ds
        .ontology()
        .open_at(&snap, &req(), &tight)
        .err()
        .expect("terminology probe must refuse unmetered 16 KiB literal decode");
    assert!(
        matches!(
            err,
            Error::BudgetExceeded(ref b) if b.kind == crate::error::BudgetKind::Memory
        ),
        "expected Memory BudgetExceeded, got {err:?}"
    );

    // 2. Carried-forward large unmapped assertion sample must be admitted before cloning/mutation.
    let (_dir2, ds2) = persistent(&format!(":A a owl:Class . :x :unknownPred \"{huge}\" ."));
    let strict_req = OntologyRequest {
        mode: sparkles_owl::read::Mode::Strict,
        ..req()
    };
    let c = ClassifyRequest {
        assertions: true,
        threads: 1,
        ..Default::default()
    };
    let warm = ds2.ontology().classify(&strict_req, &c, &opts()).unwrap();
    assert!(warm.retained);
    assert_eq!(warm.classification.stats.unmapped, 1);

    ds2.update(&format!("{P} INSERT DATA {{ :y a :A . }}"))
        .unwrap();
    let _ = ds2.ontology().open(&strict_req, &opts()).unwrap();
    let err = ds2
        .ontology()
        .classify(&strict_req, &c, &tight)
        .err()
        .expect("carried-forward 16 KiB unmapped triple must refuse under 8 KiB budget");
    assert!(
        matches!(
            err,
            Error::BudgetExceeded(ref b) if b.kind == crate::error::BudgetKind::Memory
        ),
        "expected Memory BudgetExceeded, got {err:?}"
    );
    assert_eq!(
        result_slot(&ds2, true, false).unwrap().id,
        warm.publication.id,
        "prior slot must be preserved on unmapped budget refusal"
    );

    // 3. Retained-map resize must admit the full new table backing (not just new - old).
    let mut init = String::from(":A a owl:Class . ");
    for i in 0..896 {
        init.push_str(&format!(":x{i} a :A . "));
    }
    let (_dir3, ds3) = persistent(&init);
    let first3 = ds3.ontology().classify(&req(), &c, &opts()).unwrap();
    assert!(first3.retained);
    ds3.update(&format!("{P} INSERT DATA {{ :x_extra a :A . }}"))
        .unwrap();
    let _ = ds3.ontology().open(&req(), &opts()).unwrap();
    let new_table = sparkles_budget::sizes::table_bytes_for::<(sparkles_owl::AxiomKind, u32)>(1792);
    let old_table = sparkles_budget::sizes::table_bytes_for::<(sparkles_owl::AxiomKind, u32)>(896);
    // Pick a budget strictly above `new_table - old_table` (+ delta overhead) and strictly
    // below `new_table`: passes under diff-only charging, refuses under full-table charging.
    let mid_budget = (new_table - old_table) + (old_table / 2);
    assert!(mid_budget < new_table);
    let mid_opts = QueryOptions {
        max_memory_bytes: Some(mid_budget as u64),
        ..opts()
    };
    let err = ds3
        .ontology()
        .classify(&req(), &c, &mid_opts)
        .err()
        .expect("retained-map resize must require full new table backing");
    assert!(
        matches!(
            err,
            Error::BudgetExceeded(ref b) if b.kind == crate::error::BudgetKind::Memory
        ),
        "expected Memory BudgetExceeded, got {err:?}"
    );
    assert_eq!(
        result_slot(&ds3, true, false).unwrap().id,
        first3.publication.id,
        "refusal must happen before mutating the kept slot"
    );
}

#[test]
fn dl_query_instances_transfers_credit_without_gap_under_pool_contention() {
    use std::sync::atomic::AtomicUsize;

    let pool = QueryPool::new(32 << 20);
    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::from_store_with(
        Store::open(&dir.path().join("db"), Default::default()).unwrap(),
        DatasetOptions {
            pool: Some(pool.clone()),
            ..Default::default()
        },
    );
    let mut body = String::from(":A a owl:Class . :B a owl:Class . :A rdfs:subClassOf :B . ");
    for i in 0..600 {
        body.push_str(&format!(
            ":individual_with_long_name_{i:04}_padding_padding_padding_padding_padding a :A . "
        ));
    }
    ds.update(&format!("{P} INSERT DATA {{ {body} }}")).unwrap();

    for combined in [false, true] {
        // Warm caches first, then run under a pool where a contending waiter tries to grab
        // freed pool capacity on any release wake.
        let mut dlq = DlQueryRequest::new(ClassExpression::Class(Class::new("http://ex.org/B")));
        dlq.answers = DlAnswers {
            subclasses: combined,
            instances: true,
            ..DlAnswers::none()
        };
        let qopts = QueryOptions {
            pool: Some(pool.clone()),
            ..opts()
        };
        let warm = ds
            .ontology()
            .dl_query_admitted(&req(), &dlq, &qopts)
            .unwrap();
        assert_eq!(warm.instances.as_ref().unwrap().len(), 600);
        drop(warm);

        // Fail-first zero-gap check: warm `no_cache` run under a shared pool where a
        // waiter grabs the pool's entire remaining capacity the instant `pool.granted()`
        // drops back below the answer's live output credit. With a release-and-reacquire gap
        // (`drop(inst_work)` before `work.grow(added)`), the waiter steals the pool and
        // `work.grow(added)` fails with ServerMemory; with direct split transfer, the
        // live output charge never drops below its target before the answer is returned.
        let baseline_opts = QueryOptions {
            pool: Some(pool.clone()),
            no_cache: true,
            ..opts()
        };
        let ans = ds
            .ontology()
            .dl_query_admitted(&req(), &dlq, &baseline_opts)
            .unwrap();
        let total_live = pool.granted();
        drop(ans);
        // 600 long-IRI instances require > 80 KiB of exact split answer credit,
        // strictly exceeding the single 64 KiB chunk held by `preparation`, so any drop
        // below `total_live - 8 KiB` during `dl_query_admitted` proves `inst_work`
        // released its live output credit before transfer.
        let baseline_reserved = total_live.saturating_sub(8 * 1024);
        let stolen = Arc::new(parking_lot::Mutex::new(
            Vec::<sparkles_budget::MemoryLease>::new(),
        ));
        let saw_gap = Arc::new(AtomicBool::new(false));
        let gap_ticket = pool.enter(
            1,
            Some(Arc::new({
                let pool = pool.clone();
                let stolen = stolen.clone();
                let saw_gap = saw_gap.clone();
                move || {
                    let cur = pool.granted();
                    if cur <= baseline_reserved {
                        saw_gap.store(true, std::sync::atomic::Ordering::Relaxed);
                        let mut guard = stolen.lock();
                        if guard.is_empty() {
                            let avail = pool.capacity().saturating_sub(cur);
                            let half = avail / 2;
                            if half > 0
                                && let Ok(l1) = pool.work_parent().reserve(half)
                            {
                                guard.push(l1);
                            }
                            let rest = avail.saturating_sub(half);
                            if rest > 0
                                && let Ok(l2) = pool.work_parent().reserve(rest)
                            {
                                guard.push(l2);
                            }
                        }
                    }
                }
            })),
        );
        let gap_ans = ds
            .ontology()
            .dl_query_admitted(&req(), &dlq, &baseline_opts)
            .expect("instance credit must transfer without a release-and-reacquire gap");
        assert!(
            !saw_gap.load(std::sync::atomic::Ordering::Relaxed),
            "pool.granted() dropped below live output credit before transfer (combined={combined})"
        );
        assert_eq!(gap_ans.instances.as_ref().unwrap().len(), 600);
        drop(gap_ticket);
        stolen.lock().clear();
        drop(gap_ans);

        // Concurrent contention: spawn multiple threads querying both instances-only and
        // combined answers against the shared pool while another waiter polls releases.
        let wakes = Arc::new(AtomicUsize::new(0));
        let ticket = pool.enter(
            pool.capacity(),
            Some(Arc::new({
                let wakes = wakes.clone();
                move || {
                    wakes.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
            })),
        );
        std::thread::scope(|s| {
            let mut handles = Vec::new();
            for _ in 0..4 {
                let ds = ds.clone();
                let dlq = dlq.clone();
                let qopts = qopts.clone();
                let pool = pool.clone();
                handles.push(s.spawn(move || {
                    let ans = ds
                        .ontology()
                        .dl_query_admitted(&req(), &dlq, &qopts)
                        .unwrap();
                    assert_eq!(ans.instances.as_ref().unwrap().len(), 600);
                    if combined {
                        assert!(ans.subclasses.is_some());
                    }
                    assert!(
                        pool.domain_stats().work_reserved > 0,
                        "live AdmittedDlQueryAnswer must retain non-zero pool credit"
                    );
                    drop(ans);
                }));
            }
            for h in handles {
                h.join().unwrap();
            }
        });
        drop(ticket);
        // Clear dataset caches and verify zero leaked pool credit.
        let retired = {
            let mut cache = ds.state().classify_cache.lock();
            std::mem::take(&mut *cache)
        };
        drop(retired);
        let ontologies = std::mem::take(&mut *ds.state().ontology_cache.lock());
        drop(ontologies);
        assert_eq!(
            pool.domain_stats().work_reserved,
            0,
            "all work credit must be released after dropping answers and caches (combined={combined})"
        );
    }
}

#[test]
fn kept_assertions_diff_enforces_budget_before_reading_wide_other_graph_wal_txn() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(
        &dir.path().join("db"),
        crate::store::StoreOptions {
            bulk_threshold: 100_000,
            ..Default::default()
        },
    )
    .unwrap();
    let ds = Dataset::from_store_with(store, DatasetOptions::default());
    ds.update(&format!(
        "{P} INSERT DATA {{ GRAPH <urn:ga> {{ :A a owl:Class . :x a :A . }} }}"
    ))
    .unwrap();
    let req_a = OntologyRequest {
        graphs: vec![GraphRef::Named("urn:ga".into())],
        ..req()
    };
    let c = ClassifyRequest {
        assertions: true,
        threads: 1,
        ..Default::default()
    };
    let warm = ds.ontology().classify(&req_a, &c, &opts()).unwrap();
    assert!(warm.retained);

    // Commit a wide transaction (~132 KiB in the WAL) exclusively to another graph.
    let mut other = format!("{P} INSERT DATA {{ GRAPH <urn:other> {{ ");
    for i in 0..4_000 {
        other.push_str(&format!(":s{i} :p :o{i} . "));
    }
    other.push_str("} }");
    ds.update(&other).unwrap();

    // Warm terminology cache separately so `classify` exercises `try_diff_assertions` on the WAL.
    let _ = ds.ontology().open(&req_a, &opts()).unwrap();
    let tight = QueryOptions {
        max_memory_bytes: Some(32 * 1024),
        ..opts()
    };
    let err =
        ds.ontology().classify(&req_a, &c, &tight).err().expect(
            "capped kept classify must refuse before reading a 132 KiB other-graph WAL txn",
        );
    assert!(
        matches!(
            err,
            Error::BudgetExceeded(ref b) if b.kind == crate::error::BudgetKind::Memory
        ),
        "expected Memory BudgetExceeded, got {err:?}"
    );
    assert_eq!(
        result_slot(&ds, true, false).unwrap().id,
        warm.publication.id,
        "prior slot must be preserved on WAL cursor budget refusal"
    );
}

#[test]
fn retained_assertion_map_reserves_across_two_growth_thresholds_and_refuses_before_mutation() {
    // Fill a 128-bucket table completely (112 entries).
    let mut init = String::from(":A a owl:Class . ");
    for i in 0..112 {
        init.push_str(&format!(":x{i} a :A . "));
    }
    let (_dir, ds) = persistent(&init);
    let c = ClassifyRequest {
        assertions: true,
        threads: 1,
        ..Default::default()
    };
    let warm = ds.ontology().classify(&req(), &c, &opts()).unwrap();
    assert!(warm.retained);

    // Adding 113 distinct assertions crosses two growth thresholds: 128 -> 256 -> 512 buckets.
    let mut add = format!("{P} INSERT DATA {{ ");
    for i in 0..113 {
        add.push_str(&format!(":y{i} a :A . "));
    }
    add.push('}');
    ds.update(&add).unwrap();
    let _ = ds.ontology().open(&req(), &opts()).unwrap();

    let table_256 = sparkles_budget::sizes::table_bytes_for::<(sparkles_owl::AxiomKind, u32)>(224);
    let table_512 = sparkles_budget::sizes::table_bytes_for::<(sparkles_owl::AxiomKind, u32)>(448);
    // Cap strictly below the 512-bucket backing must refuse before mutating the retained slot.
    let mid_budget = (table_256 + table_512) / 2;
    assert!(mid_budget < table_512);
    let tight = QueryOptions {
        max_memory_bytes: Some(mid_budget as u64),
        ..opts()
    };
    let err = ds
        .ontology()
        .classify(&req(), &c, &tight)
        .err()
        .expect("two-threshold retained map growth must refuse before mutation");
    assert!(
        matches!(
            err,
            Error::BudgetExceeded(ref b) if b.kind == crate::error::BudgetKind::Memory
        ),
        "expected Memory BudgetExceeded, got {err:?}"
    );
    assert_eq!(
        result_slot(&ds, true, false).unwrap().id,
        warm.publication.id,
        "prior slot must be preserved on two-threshold refusal"
    );

    // When admitted, the patch must reserve up front so the insertion loop performs 0 resizes
    // (avoiding the 256+512 bucket intermediate overlap).
    RETAINED_PATCH_LOOP_RESIZES.with(|n| n.set(0));
    let grown = ds.ontology().classify(&req(), &c, &opts()).unwrap();
    assert!(grown.retained);
    assert_eq!(
        RETAINED_PATCH_LOOP_RESIZES.with(|n| n.get()),
        0,
        "patch must reserve full target capacity before inserting so no intermediate resize occurs"
    );
}

#[test]
fn retained_assertion_map_tracks_tombstones_and_admits_tombstone_triggered_resize() {
    use rustc_hash::FxHashMap;
    use sparkles_owl::{Axiom, AxiomKind, NamedIndividual};

    // Build 896 assertions filling a 1024-bucket table, and find one whose removal leaves
    // a tombstone (reducing hashbrown's reported `capacity()` from 896 to 895 while keeping
    // the 1024-bucket allocation).
    let mut init = String::from(":A a owl:Class . ");
    let mut sim: FxHashMap<AxiomKind, u32> = FxHashMap::default();
    let cls = ClassExpression::Class(Class::new("http://ex.org/A"));
    let mut keys = Vec::with_capacity(896);
    for i in 0..896 {
        init.push_str(&format!(":t{i:04} a :A . "));
        let k = Axiom::class_assertion(
            cls.clone(),
            Individual::Named(NamedIndividual::new(format!("http://ex.org/t{i:04}"))),
        )
        .kind;
        sim.insert(k.clone(), 1);
        keys.push((i, k));
    }
    assert_eq!(sim.len(), 896);
    assert_eq!(sim.capacity(), 896);
    let tombstone_idx = keys
        .iter()
        .find_map(|(i, k)| {
            let mut copy = sim.clone();
            copy.remove(k);
            (copy.capacity() == copy.len()).then_some(*i)
        })
        .expect("a full 1024-bucket table has at least one tombstone-leaving key");

    let (_dir, ds) = persistent(&init);
    let c = ClassifyRequest {
        assertions: true,
        threads: 1,
        ..Default::default()
    };
    let warm = ds.ontology().classify(&req(), &c, &opts()).unwrap();
    assert!(warm.retained);

    // Delete the tombstone-leaving assertion and re-classify via incremental patch.
    ds.update(&format!(
        "{P} DELETE DATA {{ :t{tombstone_idx:04} a :A . }}"
    ))
    .unwrap();
    let after_del = ds.ontology().classify(&req(), &c, &opts()).unwrap();
    assert!(after_del.retained);

    // Now insert 1 new assertion. Because a tombstone reduced reported capacity to 895
    // while 896 entries fill > half of the 1024-bucket backing, hashbrown doubles the
    // table to 2048 buckets (`cap = 1792`), NOT 1024 buckets (`cap = 896`).
    ds.update(&format!("{P} INSERT DATA {{ :t_extra a :A . }}"))
        .unwrap();
    let _ = ds.ontology().open(&req(), &opts()).unwrap();

    let old_table = sparkles_budget::sizes::table_bytes_for::<(AxiomKind, u32)>(896);
    let grown_table = sparkles_budget::sizes::table_bytes_for::<(AxiomKind, u32)>(1792);
    // Pick a budget strictly above `old_table` (+ WAL/delta overhead) and strictly below
    // `grown_table`: passes if prediction uses reduced reported capacity (895 -> 896),
    // refuses if prediction uses the actual 1024-bucket backing (896 -> 1792).
    let mid_budget = old_table + old_table / 2;
    assert!(mid_budget < grown_table);
    let mid_opts = QueryOptions {
        max_memory_bytes: Some(mid_budget as u64),
        ..opts()
    };
    let err = ds
        .ontology()
        .classify(&req(), &c, &mid_opts)
        .err()
        .expect("tombstone-triggered resize to 2048 buckets must refuse before mutation");
    assert!(
        matches!(
            err,
            Error::BudgetExceeded(ref b) if b.kind == crate::error::BudgetKind::Memory
        ),
        "expected Memory BudgetExceeded, got {err:?}"
    );
    assert_eq!(
        result_slot(&ds, true, false).unwrap().id,
        after_del.publication.id,
        "prior slot must be preserved on tombstone-resize refusal"
    );
}

#[test]
fn delta_mapping_admits_overlap_for_large_literal_and_duplicate_key() {
    // 1. Single large mapped literal: cap admits decoder alone, refuses decoder + map_scratch.
    let (_dir, ds) = persistent(":A a owl:Class . :dp a owl:DatatypeProperty . :x a :A .");
    let c = ClassifyRequest {
        assertions: true,
        threads: 1,
        ..Default::default()
    };
    let warm = ds.ontology().classify(&req(), &c, &opts()).unwrap();
    assert!(warm.retained);

    let big_len = 32 * 1024usize;
    let big = "Z".repeat(big_len);
    ds.update(&format!("{P} INSERT DATA {{ :x :dp \"{big}\" . }}"))
        .unwrap();
    let opened = ds.ontology().open(&req(), &opts()).unwrap();

    // Measure the exact decoder peak for the single large literal triple.
    let snap = ds.store().snapshot();
    let s_id = snap.lookup_iri("http://ex.org/x").unwrap();
    let p_id = snap.lookup_iri("http://ex.org/dp").unwrap();
    let lit = oxrdf::Term::Literal(oxrdf::Literal::new_simple_literal(big.clone()));
    let o_id = snap.lookup_key(&sparkles_core::id::term_key(&lit)).unwrap();
    let mut probe_mem = crate::reasoning::memory::Memory::new(None, None);
    let mut noop = || Ok(());
    for id in [s_id, p_id, o_id] {
        crate::reasoning::memory::term(&snap, id, &mut probe_mem, &mut noop).unwrap();
    }
    let decoder_bytes = probe_mem.bytes();
    drop(opened);

    // `map_scratch = 512 + 2 * triple_payload` (~64 KiB for a 32 KiB literal).
    // A cap of `decoder_bytes + big_len` admits the decoder + WAL/delta overhead
    // (~8 KiB) cleanly, while refusing `decoder_bytes + map_scratch`.
    let single_cap = decoder_bytes + big_len as u64;
    let single_opts = QueryOptions {
        max_memory_bytes: Some(single_cap),
        ..opts()
    };
    let err = ds
        .ontology()
        .classify(&req(), &c, &single_opts)
        .err()
        .expect("delta mapping must refuse when decoded triple + mapped axiom overlap exceeds cap");
    assert!(
        matches!(
            err,
            Error::BudgetExceeded(ref b) if b.kind == crate::error::BudgetKind::Memory
        ),
        "expected Memory BudgetExceeded, got {err:?}"
    );
    assert_eq!(
        result_slot(&ds, true, false).unwrap().id,
        warm.publication.id,
        "prior slot must be preserved on delta mapping overlap refusal"
    );

    // 2. Duplicate mapped key across two named graphs: Quad 1 fits with overlap,
    // Quad 2 maps to the same `DataPropertyAssertion` key while Quad 1's ~32 KiB key
    // is already retained in `net`, so Quad 2's decoder fits alone but its overlap refuses.
    let (_dir2, ds2) = persistent("");
    ds2.update(&format!(
        "{P} INSERT DATA {{
            GRAPH <urn:g1> {{ :A a owl:Class . :dp a owl:DatatypeProperty . :x a :A . }}
            GRAPH <urn:g2> {{ :A a owl:Class . :dp a owl:DatatypeProperty . :x a :A . }}
        }}"
    ))
    .unwrap();
    let req2 = OntologyRequest {
        graphs: vec![
            GraphRef::Named("urn:g1".into()),
            GraphRef::Named("urn:g2".into()),
        ],
        ..req()
    };
    let warm2 = ds2.ontology().classify(&req2, &c, &opts()).unwrap();
    assert!(warm2.retained);

    ds2.update(&format!(
        "{P} INSERT DATA {{
            GRAPH <urn:g1> {{ :x :dp \"{big}\" . }}
            GRAPH <urn:g2> {{ :x :dp \"{big}\" . }}
        }}"
    ))
    .unwrap();
    let _ = ds2.ontology().open(&req2, &opts()).unwrap();

    // Quad 1 peak is `wal_vec + decoder_bytes + 2*big_len`.
    // Quad 2 decoder-only peak is `wal_vec + big_len + decoder_bytes` (< Quad 1 peak).
    // Quad 2 overlap peak is `wal_vec + big_len + decoder_bytes + 2*big_len` (= Quad 1 peak + big_len).
    // Picking `decoder_bytes + 2*big_len + big_len / 2` admits Quad 1 and Quad 2's decoder
    // alone, and refuses Quad 2's mapping overlap!
    let dup_cap = decoder_bytes + (big_len as u64 * 2) + (big_len as u64 / 2);
    let dup_opts = QueryOptions {
        max_memory_bytes: Some(dup_cap),
        ..opts()
    };
    let err2 = ds2
        .ontology()
        .classify(&req2, &c, &dup_opts)
        .err()
        .expect("duplicate mapped key must still admit mapping overlap before dropping credit");
    assert!(
        matches!(
            err2,
            Error::BudgetExceeded(ref b) if b.kind == crate::error::BudgetKind::Memory
        ),
        "expected Memory BudgetExceeded, got {err2:?}"
    );
    assert_eq!(
        result_slot(&ds2, true, false).unwrap().id,
        warm2.publication.id,
        "prior slot must be preserved on duplicate-key mapping refusal"
    );
}

#[test]
fn incompatible_refusal_preserves_concurrent_kept_read_lru_touch() {
    struct CapRestore(usize);
    impl Drop for CapRestore {
        fn drop(&mut self) {
            TEST_RETENTION_CAP.with(|c| c.set(self.0));
        }
    }

    let (_dir, ds) = persistent("");
    ds.update(&format!(
        "{P} INSERT DATA {{
            GRAPH <urn:ga> {{ :A a owl:Class . :B a owl:Class . :A rdfs:subClassOf :B . :x a :A . }}
            GRAPH <urn:gb> {{ :C a owl:Class . :y a :C . }}
        }}"
    ))
    .unwrap();
    let req_a = OntologyRequest {
        graphs: vec![GraphRef::Named("urn:ga".into())],
        ..req()
    };
    let req_b = OntologyRequest {
        graphs: vec![GraphRef::Named("urn:gb".into())],
        ..req()
    };

    // Warm 3 slots in order: (true, false) oldest, (false, false) second, (false, true) newest.
    let kept_a = ds
        .ontology()
        .classify(
            &req_a,
            &ClassifyRequest {
                assertions: true,
                el_only: false,
                threads: 1,
                ..Default::default()
            },
            &opts(),
        )
        .unwrap();
    assert!(kept_a.retained);
    let id_a = kept_a.publication.id;
    for (a, e) in [(false, false), (false, true)] {
        let k = ds
            .ontology()
            .classify(
                &req_a,
                &ClassifyRequest {
                    assertions: a,
                    el_only: e,
                    threads: 1,
                    ..Default::default()
                },
                &opts(),
            )
            .unwrap();
        assert!(k.retained);
    }

    let bytes_of = |a: bool, e: bool| -> usize {
        ds.state()
            .classify_cache
            .lock()
            .slot(a, e)
            .entry
            .as_ref()
            .map_or(0, |en| en.retained_bytes)
    };
    let b_tf = bytes_of(true, false);
    let b_ff = bytes_of(false, false);
    let b_ft = bytes_of(false, true);
    assert!(b_tf > 0 && b_ff > 0 && b_ft > 0);

    // Pause graph B's incompatible flight on slot (true, false) during pre-mutation admission.
    let (entered_tx, entered_rx) = mpsc::channel();
    let (resume_tx, resume_rx) = mpsc::channel();
    let ds_b = ds.clone();
    let req_b_c = req_b.clone();
    let flight_b = std::thread::spawn(move || {
        BEFORE_ADMIT.with(|h| {
            *h.borrow_mut() = Some(Box::new(move || {
                let _ = entered_tx.send(());
                let _ = resume_rx.recv_timeout(Duration::from_secs(10));
            }));
        });
        REFUSE_ADMISSION.with(|f| f.set(true));
        ds_b.ontology().classify(
            &req_b_c,
            &ClassifyRequest {
                assertions: true,
                el_only: false,
                threads: 1,
                ..Default::default()
            },
            &opts(),
        )
    });
    entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("graph B flight entered pre-mutation admission");

    // While graph B is paused in admission, read graph A by exact result ID.
    let hit = read(
        &ds,
        &req_a,
        &KeptQuery {
            assertions: true,
            el_only: false,
            result_id: Some(id_a),
            ..Default::default()
        },
    );
    assert_eq!(hit.status, Status::Available);
    assert_eq!(hit.result.unwrap().result_id, id_a);

    // Resume graph B so it refuses and restores graph A without rolling back the LRU touch.
    let _ = resume_tx.send(());
    let err_b = flight_b.join().unwrap().err().expect("graph B must refuse");
    assert!(matches!(err_b, Error::Timeout));

    // Force exactly one eviction by classifying slot (true, true) under a 3-slot cap.
    // Because graph A in (true, false) was just touched, (false, false) must be evicted,
    // NOT (true, false).
    let cap = b_tf + b_ft + b_tf + b_ff / 2;
    {
        let _restore = CapRestore(TEST_RETENTION_CAP.with(|c| c.replace(cap)));
        let k_tt = ds
            .ontology()
            .classify(
                &req_a,
                &ClassifyRequest {
                    assertions: true,
                    el_only: true,
                    threads: 1,
                    ..Default::default()
                },
                &opts(),
            )
            .unwrap();
        assert!(k_tt.retained);
        assert!(
            result_slot(&ds, false, false).is_none(),
            "slot (false, false) should be evicted as LRU after concurrent read touched (true, false)"
        );
        assert_eq!(
            result_slot(&ds, true, false).map(|p| p.id),
            Some(id_a),
            "graph A in (true, false) must survive eviction because its concurrent read touch was preserved"
        );
    }
}

#[test]
fn kept_assertions_horn_individuals_keys_universal_data_and_eager_parity() {
    use crate::DatasetOptions;
    use crate::store::Store;
    use sparkles_core::sparql::pool::QueryPool;

    // 1. Persistent dataset with Horn + individuals + HasKey + owl:topObjectProperty + data
    //    restrictions under default `assertions: true` (coordinating item 753 with item 590).
    let dir = tempfile::tempdir().unwrap();
    let pool = QueryPool::with_retained_capacity(64 << 20, 64 << 20).unwrap();
    let ds = Dataset::from_store_with(
        Store::open(&dir.path().join("horn_db"), Default::default()).unwrap(),
        DatasetOptions {
            pool: Some(pool.clone()),
            ..Default::default()
        },
    );
    ds.update(
        "PREFIX : <http://ex.org/>
         PREFIX owl: <http://www.w3.org/2002/07/owl#>
         PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
         PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>
         INSERT DATA {
           :r a owl:ObjectProperty .
           :rinv a owl:ObjectProperty ; owl:inverseOf :r .
           :code a owl:DatatypeProperty , owl:FunctionalProperty .
           :Person a owl:Class ; owl:hasKey ( :r :code ) ;
             rdfs:subClassOf [ a owl:Restriction ; owl:onProperty :r ; owl:allValuesFrom :Tag ] .
           :Tag a owl:Class .
           :Trigger a owl:Class ;
             rdfs:subClassOf [ a owl:Restriction ; owl:onProperty owl:topObjectProperty ; owl:allValuesFrom :Global ] .
           :Global a owl:Class .
           :K a owl:Class ; rdfs:subClassOf :L .
           :L a owl:Class .
           :alice a :Person ; :r :x ; :code 7 .
           :bob a :Person ; :r :x ; :code 7 .
           :t1 a :Trigger .
         }",
    )
    .unwrap();

    let creq = ClassifyRequest {
        assertions: true,
        threads: 1,
        ..Default::default()
    };
    let fresh_opts = QueryOptions {
        no_cache: true,
        ..opts()
    };
    let check_parity = |ds: &Dataset, creq: &ClassifyRequest, label: &str| {
        let kept = ds.ontology().classify(&req(), creq, &opts()).unwrap();
        let fresh = ds.ontology().classify(&req(), creq, &fresh_opts).unwrap();
        assert_eq!(
            kept.classification.consistent, fresh.classification.consistent,
            "{label}: consistent"
        );
        assert_eq!(
            kept.classification.consistency, fresh.classification.consistency,
            "{label}: consistency"
        );
        assert_eq!(
            kept.classification.complete, fresh.classification.complete,
            "{label}: complete"
        );
        assert_eq!(
            kept.classification.taxonomy.axioms(),
            fresh.classification.taxonomy.axioms(),
            "{label}: taxonomy"
        );
        assert_eq!(kept.excluded.as_ref(), fresh.excluded.as_ref(), "{label}");
        kept
    };

    let c0 = check_parity(&ds, &creq, "horn cold");
    assert!(c0.retained());
    let pub0 = c0.publication.id;

    // ABox-only commit: exercises item 590's WAL log diff + item 753's incremental Horn+indiv.
    ds.update(
        "PREFIX : <http://ex.org/>
         INSERT DATA { :charlie a :K . }",
    )
    .unwrap();
    let c1 = check_parity(&ds, &creq, "horn abox insert");
    assert!(c1.retained());
    assert!(
        c1.classification.stats.incremental,
        "expected incremental Horn+indiv classification after ABox edit"
    );

    // Pre-mutation refusal (deadline, cancellation, tight memory) preserves the prior kept slot.
    ds.update(
        "PREFIX : <http://ex.org/>
         INSERT DATA { :dave a :L . }",
    )
    .unwrap();
    let pub_before_refusal = result_slot(&ds, true, false).unwrap().id;
    let expired = QueryOptions {
        deadline: Some(std::time::Instant::now() - Duration::from_secs(1)),
        ..opts()
    };
    assert!(matches!(
        ds.ontology().classify(&req(), &creq, &expired),
        Err(Error::Timeout)
    ));
    assert_eq!(
        result_slot(&ds, true, false).unwrap().id,
        pub_before_refusal
    );
    let cancelled = QueryOptions {
        cancel: Some(Arc::new(std::sync::atomic::AtomicBool::new(true))),
        ..opts()
    };
    assert!(matches!(
        ds.ontology().classify(&req(), &creq, &cancelled),
        Err(Error::Cancelled)
    ));
    assert_eq!(
        result_slot(&ds, true, false).unwrap().id,
        pub_before_refusal
    );
    let tight_mem = QueryOptions {
        max_memory_bytes: Some(1),
        ..opts()
    };
    assert!(matches!(
        ds.ontology().classify(&req(), &creq, &tight_mem),
        Err(Error::BudgetExceeded(_))
    ));
    assert_eq!(
        result_slot(&ds, true, false).unwrap().id,
        pub_before_refusal
    );
    assert_ne!(pub_before_refusal, pub0);

    // Normal classification after refusals succeeds incrementally and matches fresh.
    let c2 = check_parity(&ds, &creq, "horn after refusals");
    assert!(c2.classification.stats.incremental);

    // 2. Disjunctive counting ontology with Expansion::Eager across SPARQL edits.
    let ds_dl = Dataset::memory();
    ds_dl
        .update(
            "PREFIX : <http://ex.org/>
             PREFIX owl: <http://www.w3.org/2002/07/owl#>
             PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
             INSERT DATA {
               :r a owl:ObjectProperty .
               :A a owl:Class ;
                 rdfs:subClassOf [ a owl:Class ; owl:unionOf ( :B :C ) ] ;
                 rdfs:subClassOf [ a owl:Restriction ; owl:onProperty :r ; owl:maxQualifiedCardinality \"1\"^^<http://www.w3.org/2001/XMLSchema#nonNegativeInteger> ; owl:onClass :Q ] .
               :B a owl:Class ; rdfs:subClassOf [ a owl:Restriction ; owl:onProperty :r ; owl:someValuesFrom :F1 ] , [ a owl:Restriction ; owl:onProperty :r ; owl:someValuesFrom :F2 ] .
               :C a owl:Class ; rdfs:subClassOf [ a owl:Restriction ; owl:onProperty :r ; owl:someValuesFrom :F1 ] , [ a owl:Restriction ; owl:onProperty :r ; owl:someValuesFrom :F2 ] .
               :F1 a owl:Class ; rdfs:subClassOf :Q ; owl:disjointWith :F2 .
               :F2 a owl:Class ; rdfs:subClassOf :Q .
               :Q a owl:Class .
               :K a owl:Class ; rdfs:subClassOf :L .
               :L a owl:Class .
             }",
        )
        .unwrap();
    let eager_req = ClassifyRequest {
        assertions: true,
        expansion: Expansion::Eager,
        threads: 1,
        ..Default::default()
    };
    let d0 = check_parity(&ds_dl, &eager_req, "counting eager cold");
    assert!(d0.retained());
    // The bounds certificate projects the input onto a complete named answer.
    // Its contexts belong to that snapshot and cannot take edits to the original axioms.
    assert!(
        d0.classification.stats.bounds_certified,
        "{:?}",
        d0.classification.stats
    );
    let leaf = Class::new("http://ex.org/Leaf");
    assert!(d0.classification.taxonomy.node_of(&leaf).is_none());
    ds_dl
        .update("PREFIX : <http://ex.org/> PREFIX owl: <http://www.w3.org/2002/07/owl#> PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#> INSERT DATA { :Leaf a owl:Class ; rdfs:subClassOf :K . }")
        .unwrap();
    let d1 = check_parity(&ds_dl, &eager_req, "counting eager leaf");
    assert!(d1.retained() && !d1.reused);
    assert!(!d1.classification.stats.incremental);
    assert!(
        d1.classification.stats.bounds_certified,
        "{:?}",
        d1.classification.stats
    );
    assert!(
        d1.classification
            .taxonomy
            .is_subclass(&leaf, &Class::new("http://ex.org/L"))
    );
    assert!(
        d1.classification
            .taxonomy
            .is_unsatisfiable(&Class::new("http://ex.org/A"))
    );
}

#[test]
fn durable_classify_job_preserves_item_589_with_incremental_horn_individuals() {
    use crate::jobs::{Caller, ClassifyRun, Submission};
    use oxrdf::NamedNode;
    use sparkles_core::jobs::{Definition, Settings};
    use std::sync::atomic::AtomicBool;

    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path().join("job_db")).unwrap();
    ds.update(
        "PREFIX : <http://ex.org/>
         PREFIX owl: <http://www.w3.org/2002/07/owl#>
         PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
         INSERT DATA {
           :r a owl:ObjectProperty .
           :rinv a owl:ObjectProperty ; owl:inverseOf :r .
           :A a owl:Class ;
             rdfs:subClassOf [ a owl:Restriction ; owl:onProperty :r ; owl:allValuesFrom :B ] .
           :B a owl:Class .
           :K a owl:Class ; rdfs:subClassOf :L .
           :L a owl:Class .
           :A owl:disjointWith :K .
           :a a :A .
         }",
    )
    .unwrap();

    let jobs = ds.jobs();
    let mut settings = Settings {
        enabled: true,
        ..Settings::default()
    };
    settings.definitions.insert(
        "horn-auto".into(),
        Definition::classify(Some("urn:inferred:horn-auto".into())),
    );
    jobs.configure(&settings).unwrap();

    let admin = Caller::admin(NamedNode::new_unchecked("http://ex.org/admin"));
    let worker = Caller::builtin();
    let stop = Arc::new(AtomicBool::new(false));

    let run_once = |key: &str, label: &str| {
        jobs.submit(
            &Submission::new("horn-auto", json!({"assertions": true, "threads": 1}), key),
            &admin,
        )
        .unwrap();
        let claimed = jobs.claim_builtin(&[], &worker).unwrap().expect("claimed");
        match jobs.run_classify(&claimed, &worker, opts(), &stop).unwrap() {
            ClassifyRun::Published { checkpoint, .. } => checkpoint,
            other => panic!("{label}: expected Published, got {other:?}"),
        }
    };

    let cp1 = run_once("k1", "initial durable horn classify");
    assert_eq!(cp1.assertions, Some(true));
    assert!(cp1.complete);
    assert!(cp1.retained);
    assert_eq!(cp1.consistency, "consistent");

    // The assertion edit makes the ontology inconsistent and changes the published taxonomy.
    let collapsed = "ASK {
        GRAPH <urn:inferred:horn-auto> {
            <http://www.w3.org/2002/07/owl#Thing>
                (<http://www.w3.org/2002/07/owl#equivalentClass>|
                 ^<http://www.w3.org/2002/07/owl#equivalentClass>) ?class .
        }
    }";
    assert!(!ds.ask(collapsed).unwrap());
    ds.update(&format!("{P} INSERT DATA {{ :a a :K . }}"))
        .unwrap();
    let cp2 = run_once("k2", "incremental durable horn classify");
    assert_eq!(cp2.assertions, Some(true));
    assert!(cp2.complete);
    assert!(cp2.retained);
    assert!(cp2.commit > cp1.commit);
    assert_eq!(cp2.consistency, "inconsistent");
    assert!(ds.ask(collapsed).unwrap());
    let at_cp2 = OntologyRequest {
        at: Some(At::Commit(cp2.commit)),
        ..req()
    };
    let kept = read(
        &ds,
        &at_cp2,
        &KeptQuery {
            assertions: true,
            ..Default::default()
        },
    );
    assert_eq!(kept.status, Status::Available);
    assert_eq!(kept.commit, cp2.commit);
    let published = result_slot(&ds, true, false).unwrap();
    assert_eq!(
        published.classification.stats.tier,
        sparkles_owl::classify::Tier::Horn
    );
    assert!(published.classification.stats.incremental);
    let fresh = ds
        .ontology()
        .classify(
            &at_cp2,
            &ClassifyRequest {
                assertions: true,
                threads: 1,
                ..Default::default()
            },
            &QueryOptions {
                no_cache: true,
                ..opts()
            },
        )
        .unwrap();
    assert_eq!(
        published.classification.taxonomy,
        fresh.classification.taxonomy
    );
    assert_eq!(
        published.classification.consistency,
        fresh.classification.consistency
    );
    assert_eq!(
        published.classification.complete,
        fresh.classification.complete
    );
    assert_eq!(published.excluded.as_ref(), fresh.excluded.as_ref());
}

/// The kept and fresh answers of an instance query for each of `classes`, which a
/// classification with assertions realizes from the same axioms. The query reads the
/// slot of `el_only`, and the kept answer must come from that slot's kept realization.
fn assert_realization_parity(
    ds: &Dataset,
    r: &OntologyRequest,
    el_only: bool,
    classes: &[&str],
    step: &str,
) {
    let answer = |q: &DlQueryRequest, o: &QueryOptions| {
        ds.ontology()
            .dl_query(r, q, o)
            .map(|a| {
                let mut names: Vec<String> = a
                    .instances
                    .unwrap_or_default()
                    .iter()
                    .map(|i| format!("{i:?}"))
                    .collect();
                names.sort();
                (a.incremental, (a.consistent, a.satisfiable, names))
            })
            .map_err(|e| e.to_string())
    };
    for c in classes {
        let mut q = DlQueryRequest::new(ClassExpression::Class(Class::new(*c)));
        q.answers = DlAnswers {
            instances: true,
            ..DlAnswers::none()
        };
        q.threads = 1;
        q.el_only = el_only;
        let (incremental, kept) = answer(&q, &opts()).unwrap();
        let (_, fresh) = answer(
            &q,
            &QueryOptions {
                no_cache: true,
                ..opts()
            },
        )
        .unwrap();
        assert!(
            incremental,
            "{step}: instances of <{c}> must come from the kept realization of el_only={el_only}"
        );
        assert_eq!(kept, fresh, "{step}: instances of <{c}> differ");
    }
}

/// The counts of the three assertion paths this thread has taken: the log diff, the
/// full scan and the remap of retyped triples.
fn paths() -> (usize, usize, usize) {
    (
        ASSERTION_DIFF_HITS.with(|c| c.get()),
        ASSERTION_SCAN_HITS.with(|c| c.get()),
        RETYPED_REMAPS.with(|c| c.get()),
    )
}

/// What one edit should make the kept assertion diff do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Expect {
    /// patch in place, remapping the triples of the retyped IRIs
    Remap,
    /// patch in place, with or without a remap: lenient mode can infer the kind a
    /// removed declaration gave, which leaves the typing as it was
    Diff,
    /// take the full scan
    Scan,
    /// take either path, the test checking parity alone
    Any,
}

const DECLARATION_BASE: &str = "
    :A a owl:Class . :B a owl:Class . :C a owl:Class .
    :r a owl:ObjectProperty .
    :A owl:disjointWith :B .
    :C rdfs:subClassOf :A .
    :i1 a :A . :i2 a :C .
    :k :q :i1 .
    :i1 :q :i2 .
    :u1 a :U .
    :j :r :i2 .
";

const DECLARATION_CLASSES: &[&str] = &[
    "http://ex.org/A",
    "http://ex.org/B",
    "http://ex.org/C",
    "http://ex.org/U",
    "http://ex.org/M",
    "http://www.w3.org/2002/07/owl#Thing",
];

/// Applies `update`, classifies through the kept state and checks every answer against
/// a fresh classification, and the path the diff took against `expect`.
fn declaration_step(
    ds: &Dataset,
    r: &OntologyRequest,
    el_only: bool,
    update: &str,
    expect: Expect,
    step: &str,
) -> classify::Classified {
    ds.update(&format!("{P} {update}")).unwrap();
    let (diffs, scans, remaps) = paths();
    let kept = assert_parity_with_fresh(ds, r, el_only, step);
    let (diffs_after, scans_after, remaps_after) = paths();
    assert!(
        kept.retained,
        "{step}: the kept classification must be retained"
    );
    // the fresh run of the parity check does not prepare kept assertions, so every
    // count here is the kept run's
    match expect {
        Expect::Remap => {
            assert_eq!(
                (
                    diffs_after - diffs,
                    scans_after - scans,
                    remaps_after - remaps
                ),
                (1, 0, 1),
                "{step}: the declaration edit must patch its retyped triples in place"
            );
        }
        Expect::Diff => {
            assert_eq!(
                (diffs_after - diffs, scans_after - scans),
                (1, 0),
                "{step}: the edit must patch the kept assertions in place"
            );
        }
        Expect::Scan => {
            assert_eq!(
                (
                    diffs_after - diffs,
                    scans_after - scans,
                    remaps_after - remaps
                ),
                (0, 1, 0),
                "{step}: the edit must take the full scan"
            );
        }
        Expect::Any => {}
    }
    assert_realization_parity(ds, r, el_only, DECLARATION_CLASSES, step);
    kept
}

/// Declaration edits that retype IRIs used by unchanged assertions patch the kept
/// assertions in place (roadmap item R4 B3-2). Forward edits, undo, mixed commits,
/// structural edits and annotation-property declarations all answer as a fresh
/// classification does, in lenient and strict mode, and the edits a patch cannot
/// describe take the full scan.
#[test]
fn declaration_edits_remap_retyped_assertions_and_match_fresh() {
    use Expect::{Any, Diff, Remap, Scan};
    for mode in [Mode::Lenient, Mode::Strict] {
        for el_only in [false, true] {
            let (_dir, ds) = persistent(DECLARATION_BASE);
            let r = OntologyRequest { mode, ..req() };
            let lenient = mode == Mode::Lenient;
            let step = |update: &str, expect: Expect, name: &str| {
                let name = format!("{mode:?}/{name}");
                declaration_step(&ds, &r, el_only, update, expect, &name)
            };
            let first = assert_parity_with_fresh(&ds, &r, el_only, "initial");
            assert!(first.retained);

            // a class declared without instances retypes nothing that is held
            step(
                "INSERT DATA { :N a owl:Class . }",
                Remap,
                "declare-unused-class",
            );
            step(
                "DELETE DATA { :N a owl:Class . }",
                Remap,
                "undeclare-unused-class",
            );

            // punning an individual as a class makes lenient mode read its untyped
            // property triples as annotations, which leave the logical axioms
            let punned = step("INSERT DATA { :k a owl:Class . }", Remap, "pun-subject");
            let unpunned = step("DELETE DATA { :k a owl:Class . }", Remap, "unpun-subject");
            assert_eq!(
                punned.classification.consistent,
                unpunned.classification.consistent
            );

            // declaring the class of an assertion: lenient mode mapped it already, strict
            // mode moves it out of the unmapped triples, which a patch cannot keep
            step(
                "INSERT DATA { :U a owl:Class . }",
                if lenient { Remap } else { Scan },
                "declare-used-class",
            );
            // declaring an untyped predicate as the object property lenient mode read it
            // as, which strict mode left unmapped
            step(
                "INSERT DATA { :q a owl:ObjectProperty . }",
                if lenient { Remap } else { Scan },
                "declare-used-property",
            );

            // a declaration and assertions of the new class in one commit: the remap
            // skips the triples the log added, which the diff mapped already
            let clash = step(
                "INSERT DATA { :M a owl:Class . :i3 a :M , :A , :B . }",
                Remap,
                "declare-with-assertions",
            );
            assert!(!clash.classification.consistent);
            let recovered = step(
                "DELETE DATA { :M a owl:Class . :i3 a :M , :A , :B . }",
                Remap,
                "undeclare-with-assertions",
            );
            assert!(recovered.classification.consistent);

            // removing a declaration that assertions use: lenient mode still maps them,
            // strict mode moves them into the unmapped triples
            step(
                "DELETE DATA { :A a owl:Class . }",
                if lenient { Diff } else { Scan },
                "undeclare-used-class",
            );
            step(
                "INSERT DATA { :A a owl:Class . }",
                if lenient { Diff } else { Scan },
                "redeclare-used-class",
            );

            // an annotation property declaration changes which triples are terminology
            step(
                "INSERT DATA { :q2 a owl:AnnotationProperty . :i1 :q2 :i2 . }",
                Scan,
                "declare-annotation-property",
            );
            step(
                "DELETE DATA { :q2 a owl:AnnotationProperty . :i1 :q2 :i2 . }",
                Scan,
                "undeclare-annotation-property",
            );

            // a structural edit with a declaration patches the assertions and leaves the
            // terminology to the classifier's own diff
            step(
                "INSERT DATA { :D a owl:Class ; owl:equivalentClass
                    [ a owl:Restriction ; owl:onProperty :r ; owl:someValuesFrom :C ] . }",
                Any,
                "declare-defined-class",
            );
            // a class assertion of a class expression adds a class node, which the
            // assertion stream filters
            step(
                "INSERT DATA { :j2 a [ a owl:Restriction ; owl:onProperty :r ;
                    owl:someValuesFrom :C ] . }",
                Scan,
                "class-expression-assertion",
            );
            step(
                "DELETE WHERE { :j2 a ?x . ?x ?p ?o . }",
                Any,
                "class-expression-assertion-removed",
            );

            // retyping an IRI between kinds in one commit, then back
            step(
                "DELETE DATA { :U a owl:Class . } ; INSERT DATA { :U a owl:NamedIndividual . }",
                if lenient { Remap } else { Scan },
                "retype-class-as-individual",
            );
            step(
                "DELETE DATA { :U a owl:NamedIndividual . } ; INSERT DATA { :U a owl:Class . }",
                if lenient { Remap } else { Scan },
                "retype-individual-as-class",
            );
        }
    }
}

/// A sequence of declaration and assertion edits applied forward and then undone in
/// reverse keeps every step equal to a fresh classification, and ends where it began.
#[test]
fn declaration_edit_sequence_forward_and_undo_matches_fresh() {
    let edits = [
        ":N1 a owl:Class .",
        ":k a owl:Class .",
        ":i4 a :N1 , :C .",
        ":q a owl:ObjectProperty .",
        ":N1 rdfs:subClassOf :B .",
        ":N2 a owl:Class . :i4 a :N2 .",
        ":r2 a owl:ObjectProperty . :i1 :r2 :i4 .",
        ":k a owl:NamedIndividual .",
    ];
    for el_only in [false, true] {
        let (_dir, ds) = persistent(DECLARATION_BASE);
        let r = req();
        let first = assert_parity_with_fresh(&ds, &r, el_only, "initial");
        // the paths of the kept classifications alone, since an instance query can
        // prepare the assertions of another slot
        let (mut scans, mut remaps) = (0, 0);
        let mut classify_step = |update: String, name: String| {
            ds.update(&format!("{P} {update}")).unwrap();
            let (_, s, m) = paths();
            assert_parity_with_fresh(&ds, &r, el_only, &name);
            let (_, s_after, m_after) = paths();
            scans += s_after - s;
            remaps += m_after - m;
            assert_realization_parity(&ds, &r, el_only, DECLARATION_CLASSES, &name);
        };
        for (i, edit) in edits.iter().enumerate() {
            classify_step(format!("INSERT DATA {{ {edit} }}"), format!("forward {i}"));
        }
        for (i, edit) in edits.iter().enumerate().rev() {
            classify_step(format!("DELETE DATA {{ {edit} }}"), format!("undo {i}"));
        }
        assert_eq!(scans, 0, "no step of the sequence needs a full scan");
        assert!(remaps > 0, "the declaration edits remap in place");
        let last = assert_parity_with_fresh(&ds, &r, el_only, "end");
        assert_eq!(
            last.publication.content_fingerprint,
            first.publication.content_fingerprint
        );
    }
}

/// A declaration edit that retypes more IRIs than the remap takes falls back to the
/// full scan and still answers as a fresh classification does.
#[test]
fn wide_declaration_edit_falls_back_to_full_scan() {
    let (_dir, ds) = persistent(DECLARATION_BASE);
    let r = req();
    assert_parity_with_fresh(&ds, &r, false, "initial");
    let mut wide = String::from("INSERT DATA {");
    for i in 0..1100 {
        wide.push_str(&format!(" :W{i} a owl:Class ."));
    }
    wide.push_str(" :i1 a :W0 . }");
    declaration_step(&ds, &r, false, &wide, Expect::Scan, "wide-declaration");
    declaration_step(
        &ds,
        &r,
        false,
        "INSERT DATA { :W2000 a owl:Class . }",
        Expect::Remap,
        "narrow-after-wide",
    );
}

/// A remap that stops part way, by a cancellation or an expired deadline, leaves the
/// kept classification as it was, and the next run patches the same edit in place.
#[test]
fn cancelled_remap_preserves_the_kept_classification() {
    let (_dir, ds) = persistent(DECLARATION_BASE);
    let r = req();
    let c = ClassifyRequest {
        assertions: true,
        threads: 1,
        ..Default::default()
    };
    let first = assert_parity_with_fresh(&ds, &r, false, "initial");
    ds.update(&format!("{P} INSERT DATA {{ :k a owl:Class . }}"))
        .unwrap();

    RETYPED_REMAP_CANCEL.with(|f| f.set(true));
    let err = ds.ontology().classify(&r, &c, &opts()).err().unwrap();
    RETYPED_REMAP_CANCEL.with(|f| f.set(false));
    assert!(matches!(err, Error::Cancelled), "{err:?}");
    assert_eq!(
        result_slot(&ds, true, false).unwrap().id,
        first.publication.id
    );

    let err = ds
        .ontology()
        .classify(
            &r,
            &c,
            &QueryOptions {
                deadline: Some(Instant::now() - Duration::from_secs(1)),
                ..opts()
            },
        )
        .err()
        .unwrap();
    assert!(matches!(err, Error::Timeout), "{err:?}");
    assert_eq!(
        result_slot(&ds, true, false).unwrap().id,
        first.publication.id
    );

    let (diffs, scans, remaps) = paths();
    let after = assert_parity_with_fresh(&ds, &r, false, "after-cancel");
    let (diffs_after, scans_after, remaps_after) = paths();
    assert_eq!(
        (
            diffs_after - diffs,
            scans_after - scans,
            remaps_after - remaps
        ),
        (1, 0, 1)
    );
    assert_ne!(after.publication.id, first.publication.id);
    assert_realization_parity(&ds, &r, false, DECLARATION_CLASSES, "after-cancel");
}

/// A cancellation that arrives after a remap that found nothing to patch, and after
/// every poll of the remap itself, still stops the request before it mutates the kept
/// state, through a classification and through an instance query alike.
#[test]
fn cancellation_after_an_empty_remap_preserves_the_kept_classification() {
    let (_dir, ds) = persistent(DECLARATION_BASE);
    let r = req();
    let c = ClassifyRequest {
        assertions: true,
        threads: 1,
        ..Default::default()
    };
    let first = assert_parity_with_fresh(&ds, &r, false, "initial");
    // a class declared without instances retypes nothing that is held
    ds.update(&format!("{P} INSERT DATA {{ :N a owl:Class . }}"))
        .unwrap();
    let cancellable = || QueryOptions {
        cancel: Some(Arc::new(AtomicBool::new(false))),
        ..opts()
    };

    let (_, _, remaps) = paths();
    RETYPED_REMAP_CANCEL_AFTER.with(|f| f.set(true));
    let err = ds.ontology().classify(&r, &c, &cancellable()).err();
    RETYPED_REMAP_CANCEL_AFTER.with(|f| f.set(false));
    assert!(matches!(err, Some(Error::Cancelled)), "{err:?}");
    assert_eq!(paths().2 - remaps, 1, "the remap must have run");
    assert_eq!(
        result_slot(&ds, true, false).unwrap().id,
        first.publication.id
    );

    let mut q = DlQueryRequest::new(ClassExpression::Class(Class::new("http://ex.org/A")));
    q.answers = DlAnswers {
        instances: true,
        ..DlAnswers::none()
    };
    q.threads = 1;
    let (_, _, remaps) = paths();
    RETYPED_REMAP_CANCEL_AFTER.with(|f| f.set(true));
    let err = ds.ontology().dl_query(&r, &q, &cancellable()).err();
    RETYPED_REMAP_CANCEL_AFTER.with(|f| f.set(false));
    assert!(matches!(err, Some(Error::Cancelled)), "{err:?}");
    assert_eq!(paths().2 - remaps, 1, "the remap must have run");
    assert_eq!(
        result_slot(&ds, true, false).unwrap().id,
        first.publication.id
    );

    let (diffs, scans, remaps) = paths();
    let after = assert_parity_with_fresh(&ds, &r, false, "after-cancel");
    let (diffs_after, scans_after, remaps_after) = paths();
    assert_eq!(
        (
            diffs_after - diffs,
            scans_after - scans,
            remaps_after - remaps
        ),
        (1, 0, 1)
    );
    assert_ne!(after.publication.id, first.publication.id);
    assert_realization_parity(&ds, &r, false, DECLARATION_CLASSES, "after-cancel");
}

/// The remap counts the rows of graphs outside the request against its limit, so a
/// retyped IRI used widely in another graph takes the full scan before the remap reads
/// its rows, and the answers still match a fresh classification.
#[test]
fn remap_counts_rows_of_excluded_graphs_against_its_limit() {
    let (_dir, ds) = persistent(DECLARATION_BASE);
    let r = OntologyRequest {
        mode: Mode::Lenient,
        ..req()
    };
    // more rows of :q in an excluded graph than the remap may read
    let mut big = String::from("INSERT DATA { GRAPH <urn:big> {");
    for i in 0..6000 {
        big.push_str(&format!(" :z{i} :q :z{} .", i + 1));
    }
    big.push_str(" } }");
    ds.update(&format!("{P} {big}")).unwrap();
    assert_parity_with_fresh(&ds, &r, false, "initial");
    // the same declaration remaps in place when the excluded graph is small
    declaration_step(
        &ds,
        &r,
        false,
        "INSERT DATA { :N a owl:Class . }",
        Expect::Remap,
        "unused-declaration",
    );
    declaration_step(
        &ds,
        &r,
        false,
        "INSERT DATA { :q a owl:ObjectProperty . }",
        Expect::Scan,
        "declare-property-used-elsewhere",
    );
    declaration_step(
        &ds,
        &r,
        false,
        "DELETE DATA { :q a owl:ObjectProperty . }",
        Expect::Scan,
        "undeclare-property-used-elsewhere",
    );
}

/// A remap whose buffer of quads does not fit a tight working-memory cap falls back to
/// the streaming full scan, which fits it, instead of failing the classification.
#[test]
fn remap_buffer_refusal_falls_back_to_full_scan() {
    // The same assertions of :q in 50 requested graphs fill the remap's buffer with
    // 4,000 quads, while the full scan streams them into 80 kept axioms.
    let graphs: Vec<String> = (0..50).map(|j| format!("urn:g{j}")).collect();
    let mut data = format!(
        "INSERT DATA {{ GRAPH <{}> {{ {DECLARATION_BASE} }}",
        graphs[0]
    );
    for g in &graphs {
        data.push_str(&format!(" GRAPH <{g}> {{"));
        for i in 0..80 {
            data.push_str(&format!(" :s{i} :q :o{i} ."));
        }
        data.push_str(" }");
    }
    data.push_str(" }");
    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path().join("db")).unwrap();
    ds.update(&format!("{P} {data}")).unwrap();
    let r = OntologyRequest {
        mode: Mode::Lenient,
        graphs: graphs.iter().map(|g| GraphRef::Named(g.clone())).collect(),
        ..req()
    };
    let c = ClassifyRequest {
        assertions: true,
        threads: 1,
        ..Default::default()
    };
    assert_parity_with_fresh(&ds, &r, false, "initial");
    // without a cap the declaration of the property that lenient mode inferred remaps
    // in place
    declaration_step(
        &ds,
        &r,
        false,
        "INSERT DATA { GRAPH <urn:g0> { :q a owl:ObjectProperty . } }",
        Expect::Remap,
        "declare",
    );
    let first = declaration_step(
        &ds,
        &r,
        false,
        "DELETE DATA { GRAPH <urn:g0> { :q a owl:ObjectProperty . } }",
        Expect::Remap,
        "undeclare",
    );
    ds.update(&format!(
        "{P} INSERT DATA {{ GRAPH <urn:g0> {{ :q a owl:ObjectProperty . }} }}"
    ))
    .unwrap();
    // open the edited ontology first, so the classifications below charge none of it
    ds.ontology().open(&r, &opts()).unwrap();

    // Raise the cap until the classification fits. The first attempt that gets past the
    // preparation of the kept assertions, while the kept result is still the one before
    // the edit, shows what the preparation does when the remap's buffer does not fit.
    let mut prepared = None;
    let mut fitted = None;
    for kb in (4u64..=4096).step_by(4) {
        let kept_before = result_slot(&ds, true, false).map(|p| p.id) == Some(first.publication.id);
        let (diffs, scans, remaps) = paths();
        let tight = QueryOptions {
            max_memory_bytes: Some(kb * 1024),
            ..opts()
        };
        let res = ds.ontology().classify(&r, &c, &tight);
        let (diffs_after, scans_after, remaps_after) = paths();
        let taken = (
            diffs_after - diffs,
            scans_after - scans,
            remaps_after - remaps,
        );
        if prepared.is_none() && taken != (0, 0, 0) {
            prepared = Some((kb, kept_before, taken));
        }
        match res {
            Ok(out) => {
                fitted = Some((kb, out));
                break;
            }
            Err(Error::BudgetExceeded(b)) if b.kind == crate::error::BudgetKind::Memory => {}
            Err(e) => panic!("unexpected error at {kb} KiB: {e:?}"),
        }
    }
    let (kb, kept_before, taken) = prepared.expect("some cap fits the preparation");
    assert!(
        kept_before,
        "at {kb} KiB the kept result must still be in place"
    );
    assert_eq!(
        taken,
        (0, 1, 0),
        "at {kb} KiB the remap buffer is refused and the diff takes the full scan"
    );
    let (_, out) = fitted.expect("some cap fits the full scan");
    assert!(out.retained);
    let kept = assert_parity_with_fresh(&ds, &r, false, "after-fallback");
    assert!(kept.reused);
    assert_realization_parity(&ds, &r, false, DECLARATION_CLASSES, "after-fallback");
}

/// A dataset reopened after declaration edits answers as a fresh classification does,
/// and a declaration edit after the reopen patches the rebuilt kept assertions.
#[test]
fn declaration_edits_across_reopen_match_fresh() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    let remapped = {
        let ds = Dataset::open(path.clone()).unwrap();
        ds.update(&format!("{P} INSERT DATA {{ {DECLARATION_BASE} }}"))
            .unwrap();
        assert_parity_with_fresh(&ds, &req(), false, "initial");
        declaration_step(
            &ds,
            &req(),
            false,
            "INSERT DATA { :k a owl:Class . }",
            Expect::Remap,
            "before-reopen",
        )
        .publication
        .id
    };
    let ds = Dataset::open(path).unwrap();
    // the reopened dataset serves the publication the remap made, unchanged, before
    // any query can classify again
    let reopened = ds
        .ontology()
        .classify(
            &req(),
            &ClassifyRequest {
                assertions: true,
                threads: 1,
                ..Default::default()
            },
            &opts(),
        )
        .unwrap();
    assert!(
        reopened.reused,
        "the reopened classification must be the kept one"
    );
    assert_eq!(reopened.publication.id, remapped);
    assert_parity_with_fresh(&ds, &req(), false, "reopened");
    assert_realization_parity(&ds, &req(), false, DECLARATION_CLASSES, "reopened");
    declaration_step(
        &ds,
        &req(),
        false,
        "DELETE DATA { :k a owl:Class . }",
        Expect::Any,
        "first-edit-after-reopen",
    );
    declaration_step(
        &ds,
        &req(),
        false,
        "INSERT DATA { :N a owl:Class . }",
        Expect::Remap,
        "second-edit-after-reopen",
    );
}

/// The time of one declaration edit's classification in a large ABox, patched in place
/// and through the full scan the diff took before, on one binary. Run with
/// `--ignored --nocapture` to read the ratio.
#[test]
#[ignore = "timing; run by hand"]
fn declaration_edit_in_a_large_abox_timing() {
    let individuals: usize = std::env::var("SPARKLES_DECL_ABOX")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(50_000);
    let c = ClassifyRequest {
        assertions: true,
        threads: 1,
        ..Default::default()
    };
    let run = |remap: bool| -> Vec<Duration> {
        let (_dir, ds) = persistent(DECLARATION_BASE);
        let mut batch = String::new();
        for i in 0..individuals {
            batch.push_str(&format!(":x{i} a :C ; :r :x{} . ", (i + 1) % individuals));
            if (i + 1) % 10_000 == 0 || i + 1 == individuals {
                ds.update(&format!("{P} INSERT DATA {{ {batch} }}"))
                    .unwrap();
                batch.clear();
            }
        }
        ds.ontology().classify(&req(), &c, &opts()).unwrap();
        RETYPED_REMAP_OFF.with(|f| f.set(!remap));
        let mut times = Vec::new();
        for i in 0..5 {
            let update = if i % 2 == 0 {
                "INSERT DATA { :N a owl:Class . }"
            } else {
                "DELETE DATA { :N a owl:Class . }"
            };
            ds.update(&format!("{P} {update}")).unwrap();
            let start = Instant::now();
            let out = ds.ontology().classify(&req(), &c, &opts()).unwrap();
            times.push(start.elapsed());
            assert!(out.retained);
            let s = &out.classification.stats;
            println!(
                "remap={remap} edit {i}: total {:?}, index {:?}, saturation {:?}, marking {:?}, taxonomy {:?}, coverage {:?}",
                start.elapsed(),
                s.index,
                s.saturation,
                s.marking,
                s.taxonomy,
                s.coverage
            );
        }
        RETYPED_REMAP_OFF.with(|f| f.set(false));
        let fresh = ds
            .ontology()
            .classify(
                &req(),
                &c,
                &QueryOptions {
                    no_cache: true,
                    ..opts()
                },
            )
            .unwrap();
        let kept = ds.ontology().classify(&req(), &c, &opts()).unwrap();
        assert_eq!(
            kept.publication.content_fingerprint,
            fresh.publication.content_fingerprint
        );
        times.sort();
        times
    };
    let remapped = run(true);
    let scanned = run(false);
    let median = |t: &[Duration]| t[t.len() / 2];
    println!(
        "declaration edit over {individuals} individuals: remap median {:?} {:?}, full scan median {:?} {:?}, ratio {:.1}",
        median(&remapped),
        remapped,
        median(&scanned),
        scanned,
        median(&scanned).as_secs_f64() / median(&remapped).as_secs_f64()
    );
}

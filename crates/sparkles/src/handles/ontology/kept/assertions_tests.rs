use super::*;
use crate::access::{GraphAccess, GraphRule, Graphs};
use crate::branch::BranchOptions;
use crate::handles::ontology::classify::{
    self, ASSERTION_DIFF_HITS, ASSERTION_SCAN_HITS, ClassifyRequest, REFUSE_ADMISSION,
};
use crate::handles::ontology::dl_query::{DlAnswers, DlQueryRequest};
use crate::store::Store;
use crate::{Dataset, DatasetOptions};
use sparkles_core::sparql::pool::QueryPool;
use sparkles_owl::classify::{Consistency, Taxonomy};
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

            // 11. Punning an existing undeclared predicate as NamedIndividual (typing fallback).
            ds.update(&format!("{P} INSERT DATA {{ :ind1 :pun :ind2 . }}"))
                .unwrap();
            let _ = assert_parity_with_fresh(&ds, &req(), el_only, "undeclared-pred-before-pun");
            let scans_before = ASSERTION_SCAN_HITS.with(|c| c.get());
            ds.update(&format!(
                "{P} INSERT DATA {{ :pun a owl:NamedIndividual . }}"
            ))
            .unwrap();
            let _ = assert_parity_with_fresh(&ds, &req(), el_only, "punned-named-ind");
            assert!(
                ASSERTION_SCAN_HITS.with(|c| c.get()) > scans_before,
                "punning a live assertion predicate must fall back to full scan"
            );
            ds.update(&format!(
                "{P} DELETE DATA {{ :ind1 :pun :ind2 . :pun a owl:NamedIndividual . }}"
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
    h.with_kept(&opened, &req(), true, false, &opts(), "classify", |_e| {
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
    })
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
            h.with_kept(&o, &req(), true, false, &options, "classify", |_| {
                Ok(((), true))
            })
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
    let _warm = assert_parity_with_fresh(&ds, &req(), false, "dlq-warm");
    let mut dlq = DlQueryRequest::new(ClassExpression::Class(Class::new("http://ex.org/C")));
    dlq.answers = DlAnswers {
        instances: true,
        ..DlAnswers::none()
    };
    let ans = ds.ontology().dl_query(&req(), &dlq, &opts()).unwrap();
    assert!(ans.incremental);
    assert_eq!(
        ans.instances,
        Some(vec![Individual::named("http://ex.org/y")])
    );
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
    ds.update(&format!("{P} INSERT DATA {{ :z :r :x . }}"))
        .unwrap();
    let ans2 = ds.ontology().dl_query(&req(), &dlq, &opts()).unwrap();
    assert!(ans2.incremental);
    assert_eq!(
        ans2.instances,
        Some(vec![
            Individual::named("http://ex.org/y"),
            Individual::named("http://ex.org/z"),
        ])
    );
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

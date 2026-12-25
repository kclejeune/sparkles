//! Reports as triples (C22 §4).

use super::*;
use crate::graphrag::report::{EntityInfo, Fact, check, render_leaf};
use serde_json::json;
use sparkles::sparql::{self, QueryOptions};
use sparkles::store::{Store, StoreOptions};
use std::collections::{BTreeSet, HashMap};

const G: &str = "urn:x-sparkles:graphrag:reports";
const C: &str = "urn:x-sparkles:graphrag:ds:0:c1";

fn fact(s: &str, p: &str, o: &str) -> Fact {
    Fact {
        s: format!("<http://ex/{s}>"),
        p: format!("<http://ex/{p}>"),
        o: o.to_string(),
        reifier: None,
    }
}

fn written() -> (Checked, Rendered) {
    let members: BTreeSet<String> = ["<http://ex/ana>", "<http://ex/team>"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let mut f2 = fact("team", "owns", "<http://ex/ledger>");
    f2.reifier = Some("<http://ex/rf1>".into());
    let facts = vec![fact("ana", "memberOf", "<http://ex/team>"), f2];
    let input = render_leaf(&members, &facts, &HashMap::<String, EntityInfo>::new());
    let out = json!({
        "title": "Team",
        "summary": "Ana's team owns the ledger.",
        "rating": 6,
        "findings": [
            {"text": "Ana is in the team.", "entities": [1, 2], "cites": [1]},
            {"text": "The team owns the ledger.", "entities": [2], "cites": [2]},
            {"text": "Made up.", "entities": [2], "cites": [9]}
        ]
    });
    let checked = check(&out, &input, &|_| None).unwrap();
    (checked, input)
}

fn report(body: Body) -> NewReport {
    NewReport {
        iri: "urn:uuid:00000000-0000-0000-0000-000000000001".into(),
        community: C.into(),
        status: Status::Unreviewed,
        source_commit: 3,
        footprint: "urn:x-sparkles:graphrag:footprint:ab".into(),
        language: "en".into(),
        activity: Some(Activity {
            model: "p/m".into(),
            input_tokens: 100,
            output_tokens: 20,
            started_at: "2026-10-23T00:00:00Z".into(),
        }),
        revision_of: None,
        body,
        evidence: None,
    }
}

fn load(quads: &[Quad]) -> Store {
    let s = Store::in_memory(StoreOptions::default());
    let text: String = quads.iter().map(|q| format!("{q} .\n")).collect();
    s.load(&[sparkles::io::Source::from_bytes(
        text.into_bytes(),
        sparkles::io::RdfFormat::NQuads,
        None,
    )])
    .unwrap();
    s
}

fn rows(s: &Store, q: &str) -> Vec<Vec<String>> {
    let mut v: Vec<Vec<String>> = sparql::query(s.snapshot(), q, &QueryOptions::default())
        .unwrap()
        .rows()
        .unwrap()
        .into_iter()
        .map(|r| {
            r.values()
                .iter()
                .map(|t| t.as_ref().map(|t| t.to_string()).unwrap_or_default())
                .collect()
        })
        .collect();
    v.sort();
    v
}

#[test]
fn a_report_reads_back_with_citations_as_triple_terms() {
    let (checked, input) = written();
    assert_eq!(checked.findings.len(), 2, "{checked:?}");
    let mut quads = community_quads(
        &CommunityRecord {
            iri: C.into(),
            level: 0,
            parent: None,
            members: vec!["<http://ex/ana>".into(), "<http://ex/team>".into()],
            fact_count: 2,
            footprint: None,
        },
        G,
    );
    quads.extend(report_quads(&report(Body::Written { checked, input }), G));
    let s = load(&quads);
    let r = rows(
        &s,
        &format!(
            "SELECT ?title ?status ?n WHERE {{ GRAPH <{G}> {{ <{C}> <{}> ?r . ?r <{RDFS_LABEL}> ?title ; <{}> ?status ; <{}> ?n }} }}",
            gr("report"),
            gr("status"),
            gr("droppedCitations")
        ),
    );
    assert_eq!(
        r,
        vec![vec![
            "\"Team\"@en".to_string(),
            "\"unreviewed\"".into(),
            "\"1\"^^<http://www.w3.org/2001/XMLSchema#integer>".into()
        ]]
    );
    // the second finding cites the fact as a triple term and its reifier
    let cites = rows(
        &s,
        &format!(
            "SELECT ?c WHERE {{ GRAPH <{G}> {{ ?f <{}> 2 ; <{}> ?c }} }}",
            gr("order"),
            gr("cites")
        ),
    );
    assert_eq!(
        cites,
        vec![
            vec!["<<( <http://ex/team> <http://ex/owns> <http://ex/ledger> )>>".to_string()],
            vec!["<http://ex/rf1>".to_string()],
        ]
    );
    let about = rows(
        &s,
        &format!(
            "SELECT ?e WHERE {{ GRAPH <{G}> {{ ?f <{}> 1 ; <{}> ?e }} }}",
            gr("order"),
            gr("about")
        ),
    );
    assert_eq!(about.len(), 2);
}

#[test]
fn deletes_remove_a_report_and_unlinked_footprints() {
    let (checked, input) = written();
    let r = report(Body::Written { checked, input });
    let mut quads = report_quads(&r, G);
    let fp = "urn:x-sparkles:graphrag:footprint:ab";
    for (p, o) in [("covers", G), ("footprint", "x")] {
        let o: Term = if p == "covers" {
            NamedNode::new_unchecked(o).into()
        } else {
            Literal::new_simple_literal(o).into()
        };
        quads.push(Quad::new(
            NamedNode::new_unchecked(fp),
            NamedNode::new_unchecked(gr(p)),
            o,
            GraphName::NamedNode(NamedNode::new_unchecked(DISCLOSURE_GRAPH)),
        ));
    }
    let s = load(&quads);
    // a linked footprint stays
    sparql::update::update(&s, &delete_unlinked_footprints(G), &QueryOptions::default()).unwrap();
    assert_eq!(
        rows(
            &s,
            &format!("SELECT ?p WHERE {{ GRAPH <{DISCLOSURE_GRAPH}> {{ <{fp}> ?p ?o }} }}")
        )
        .len(),
        2
    );
    let del = delete_subjects(G, std::slice::from_ref(&r.iri)).unwrap();
    sparql::update::update(&s, &del, &QueryOptions::default()).unwrap();
    // the community's link remains, the report, findings and activity are gone
    let left = rows(
        &s,
        &format!("SELECT ?s WHERE {{ GRAPH <{G}> {{ ?s ?p ?o }} }}"),
    );
    assert_eq!(left, vec![vec![format!("<{C}>")]]);
    sparql::update::update(&s, &delete_unlinked_footprints(G), &QueryOptions::default()).unwrap();
    assert!(
        rows(
            &s,
            &format!("SELECT ?p WHERE {{ GRAPH <{DISCLOSURE_GRAPH}> {{ ?s ?p ?o }} }}")
        )
        .is_empty()
    );
}

/// Two report configurations whose runs read the same view share a footprint (spec
/// C22b), and the one that drops it leaves it to the other.
#[test]
fn a_shared_footprint_outlives_one_of_its_reports_graphs() {
    const OTHER: &str = "urn:x-sparkles:graphrag:other";
    let fp = NamedNode::new_unchecked("urn:x-sparkles:graphrag:footprint:ab");
    let dg = GraphName::NamedNode(NamedNode::new_unchecked(DISCLOSURE_GRAPH));
    let quad =
        |p: &str, o: Term| Quad::new(fp.clone(), NamedNode::new_unchecked(gr(p)), o, dg.clone());
    let s = load(&[
        quad("covers", NamedNode::new_unchecked(G).into()),
        quad("covers", NamedNode::new_unchecked(OTHER).into()),
        quad("footprint", Literal::new_simple_literal("x").into()),
    ]);
    let left = || {
        rows(
            &s,
            &format!(
                "SELECT ?o WHERE {{ GRAPH <{DISCLOSURE_GRAPH}> {{ ?s ?p ?o }} }} ORDER BY isIRI(?o)"
            ),
        )
    };
    sparql::update::update(&s, &delete_unlinked_footprints(G), &QueryOptions::default()).unwrap();
    assert_eq!(
        left(),
        vec![vec!["\"x\"".to_string()], vec![format!("<{OTHER}>")]]
    );
    sparql::update::update(
        &s,
        &delete_unlinked_footprints(OTHER),
        &QueryOptions::default(),
    )
    .unwrap();
    assert!(left().is_empty());
}

#[test]
fn a_failed_report_keeps_its_reason() {
    let r = report(Body::Failed("every finding was dropped".into()));
    let s = load(&report_quads(&r, G));
    let got = rows(
        &s,
        &format!(
            "SELECT ?w WHERE {{ GRAPH <{G}> {{ ?r <{}> ?w }} }}",
            gr("failure")
        ),
    );
    assert_eq!(got, vec![vec!["\"every finding was dropped\"".to_string()]]);
}

#[test]
fn statuses_round_trip() {
    for s in Status::ALL {
        assert_eq!(Status::parse(s.as_str()), Some(s));
    }
    assert_eq!(Status::parse("pending"), None);
}

/// Reports go once no community links them and no linked report cites them, so a kept
/// parent's citations of a replaced child stay resolvable.
#[test]
fn unreachable_reports_go_and_cited_ones_stay() {
    let ins = |s: &str, p: &str, o: &str| {
        Quad::new(
            NamedNode::new_unchecked(s),
            NamedNode::new_unchecked(p),
            NamedNode::new_unchecked(o),
            GraphName::NamedNode(NamedNode::new_unchecked(G)),
        )
    };
    let t = RDF_TYPE;
    let rep = gr("Report");
    let quads = vec![
        // the parent community links its report, which cites the old child report
        ins("urn:c:parent", &gr("report"), "urn:r:parent"),
        ins("urn:r:parent", t, &rep),
        ins("urn:r:parent", &gr("citesReport"), "urn:r:old-child"),
        // the child community links its new report
        ins("urn:c:child", &gr("report"), "urn:r:new-child"),
        ins("urn:r:new-child", t, &rep),
        ins("urn:r:old-child", t, &rep),
        ins("urn:r:old-child#f1", &gr("about"), "http://ex/a"),
        // which in turn cites an old leaf report
        ins("urn:r:old-child", &gr("citesReport"), "urn:r:old-leaf"),
        ins("urn:r:old-leaf", t, &rep),
        ins("urn:r:old-leaf#f1", &gr("about"), "http://ex/a"),
        // a superseded report nothing cites
        ins("urn:r:gone", t, &rep),
        ins("urn:r:gone#f1", &gr("about"), "http://ex/a"),
        ins(
            "urn:r:gone#activity",
            t,
            "http://www.w3.org/ns/prov#Activity",
        ),
    ];
    let s = load(&quads);
    sparql::update::update(&s, &delete_unreachable_reports(G), &QueryOptions::default()).unwrap();
    let left: BTreeSet<String> = rows(
        &s,
        &format!("SELECT DISTINCT ?s WHERE {{ GRAPH <{G}> {{ ?s ?p ?o }} }}"),
    )
    .into_iter()
    .map(|r| r[0].clone())
    .collect();
    assert!(
        left.contains("<urn:r:old-child>") && left.contains("<urn:r:old-child#f1>"),
        "{left:?}"
    );
    // and so is the report the cited one cites (round 7)
    assert!(
        left.contains("<urn:r:old-leaf>") && left.contains("<urn:r:old-leaf#f1>"),
        "{left:?}"
    );
    assert!(
        !left.iter().any(|x| x.starts_with("<urn:r:gone")),
        "{left:?}"
    );
    // once the parent no longer cites it, the old child goes too
    sparql::update::update(
        &s,
        &format!(
            "DELETE DATA {{ GRAPH <{G}> {{ <urn:r:parent> <{}> <urn:r:old-child> }} }}",
            gr("citesReport")
        ),
        &QueryOptions::default(),
    )
    .unwrap();
    sparql::update::update(&s, &delete_unreachable_reports(G), &QueryOptions::default()).unwrap();
    let left = rows(
        &s,
        &format!("SELECT DISTINCT ?s WHERE {{ GRAPH <{G}> {{ ?s ?p ?o }} }}"),
    );
    assert!(
        !left.iter().any(|r| r[0].starts_with("<urn:r:old-")),
        "{left:?}"
    );
}

/// Under a review policy, a kept report's activity keeps the child reports it used, and
/// a person's edit keeps the report it revises with that report's activity and
/// children, through earlier edits. A report a run wrote in place of another does not
/// keep it, and an edit without a policy keeps nothing (spec C25, "Reports on accepted
/// evidence").
#[test]
fn policy_reports_keep_what_their_provenance_names() {
    let ins = |s: &str, p: &str, o: &str| {
        Quad::new(
            NamedNode::new_unchecked(s),
            NamedNode::new_unchecked(p),
            NamedNode::new_unchecked(o),
            GraphName::NamedNode(NamedNode::new_unchecked(G)),
        )
    };
    let t = RDF_TYPE;
    let rep = gr("Report");
    let rev = format!("{PROV}wasRevisionOf");
    let generated_by = format!("{PROV}wasGeneratedBy");
    let used = format!("{PROV}used");
    let pol = gr("reviewPolicy");
    let mut quads = Vec::new();
    // a generated report, with its activity, used children and predecessor
    let mut generated = |r: &str, prev: Option<&str>, children: &[&str]| {
        let act = activity_iri(r);
        quads.push(ins(r, t, &rep));
        quads.push(ins(r, &pol, "urn:policy:main"));
        quads.push(ins(r, &generated_by, &act));
        quads.push(ins(&act, t, "http://www.w3.org/ns/prov#Activity"));
        quads.push(ins(&act, &used, "urn:claim:1"));
        for c in children {
            quads.push(ins(&act, &used, c));
        }
        if let Some(p) = prev {
            quads.push(ins(r, &rev, p));
        }
    };
    // a parent whose activity used an uncited child; the child community moved on
    generated("urn:r:parent", None, &["urn:r:used-child"]);
    generated("urn:r:used-child", None, &[]);
    generated("urn:r:new-child", Some("urn:r:used-child"), &[]);
    // an edit of a generated report that replaced another, edited again
    generated(
        "urn:r:edited",
        Some("urn:r:replaced"),
        &["urn:r:edited-child"],
    );
    generated("urn:r:replaced", None, &[]);
    generated("urn:r:edited-child", None, &[]);
    generated("urn:r:replacement", Some("urn:r:old"), &[]);
    generated("urn:r:old", None, &[]);
    // a parent whose activity used a person's edit of its child, whose community has a
    // new report since: the edit stays through the parent, and so does what it edits
    generated("urn:r:edit-parent", None, &["urn:r:used-edit"]);
    generated("urn:r:edit-source", None, &[]);
    generated("urn:r:edit-successor", Some("urn:r:used-edit"), &[]);
    // a report without a policy, which a person edits below
    quads.push(ins("urn:r:plain", t, &rep));
    let mut edit = |r: &str, of: &str, policy: bool| {
        quads.push(ins(r, t, &rep));
        quads.push(ins(r, &rev, of));
        if policy {
            quads.push(ins(r, &pol, "urn:policy:main"));
            quads.push(ins(r, &gr("editOf"), of));
        }
    };
    edit("urn:r:edit-1", "urn:r:edited", true);
    edit("urn:r:edit-2", "urn:r:edit-1", true);
    edit("urn:r:used-edit", "urn:r:edit-source", true);
    edit("urn:r:plain-edit", "urn:r:plain", false);
    for (c, r) in [
        ("urn:c:parent", "urn:r:parent"),
        ("urn:c:child", "urn:r:new-child"),
        ("urn:c:edited", "urn:r:edit-2"),
        ("urn:c:replaced", "urn:r:replacement"),
        ("urn:c:plain", "urn:r:plain-edit"),
        ("urn:c:edit-parent", "urn:r:edit-parent"),
        ("urn:c:edit-child", "urn:r:edit-successor"),
    ] {
        quads.push(ins(c, &gr("report"), r));
    }
    let s = load(&quads);
    sparql::update::update(&s, &delete_unreachable_reports(G), &QueryOptions::default()).unwrap();
    let left: BTreeSet<String> = rows(
        &s,
        &format!("SELECT DISTINCT ?s WHERE {{ GRAPH <{G}> {{ ?s a <{rep}> }} }}"),
    )
    .into_iter()
    .map(|r| r[0].trim_matches(['<', '>']).to_string())
    .collect();
    for kept in [
        "urn:r:parent",
        "urn:r:used-child",
        "urn:r:new-child",
        "urn:r:edit-2",
        "urn:r:edit-1",
        "urn:r:edited",
        "urn:r:edited-child",
        "urn:r:replacement",
        "urn:r:plain-edit",
        "urn:r:used-edit",
        "urn:r:edit-source",
    ] {
        assert!(left.contains(kept), "{kept} was removed: {left:?}");
    }
    for gone in ["urn:r:replaced", "urn:r:old", "urn:r:plain"] {
        assert!(!left.contains(gone), "{gone} was kept: {left:?}");
    }
    // the kept edited report keeps its activity
    assert_eq!(
        rows(
            &s,
            &format!("SELECT ?a WHERE {{ GRAPH <{G}> {{ ?a <{used}> <urn:r:edited-child> }} }}")
        )
        .len(),
        1
    );
}

#[test]
fn parse_term_parses_rdf12_triple_terms() {
    let parsed = parse_term("<<( <http://ex/alice> <http://ex/leads> <http://ex/payments> )>>");
    let Some(Term::Triple(t)) = parsed else {
        panic!("expected triple term, got {parsed:?}");
    };
    assert_eq!(
        t.subject,
        oxrdf::NamedOrBlankNode::NamedNode(NamedNode::new_unchecked("http://ex/alice"))
    );
    assert_eq!(t.predicate, NamedNode::new_unchecked("http://ex/leads"));
    assert_eq!(
        t.object,
        Term::NamedNode(NamedNode::new_unchecked("http://ex/payments"))
    );

    let lit_triple = parse_term("<<( <http://ex/alice> <http://ex/name> \"Alice\"@en )>>");
    assert!(
        matches!(lit_triple, Some(Term::Triple(_))),
        "{lit_triple:?}"
    );
    assert_eq!(
        parse_term("<http://ex/alice>"),
        Some(Term::NamedNode(NamedNode::new_unchecked("http://ex/alice")))
    );
}

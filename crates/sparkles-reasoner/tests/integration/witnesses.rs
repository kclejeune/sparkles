//! Reasoner witnesses through the library (spec F18 §7.1): a run that asks for them keeps
//! them with the closure in the cache, an incremental run maintains them, and a run that
//! does not ask keeps none.

use oxrdf::{GraphName, NamedNode, Quad, Term, Triple};
use sparkles_core::store::{Store, StoreOptions};
use sparkles_incremental::{Atom, FactKey, Witness};
use sparkles_reasoner::{
    Cache, Extras, GraphRef, Incremental, Inputs, Method, Profile, ReasonOptions, ReasonReport,
    materialize_incremental,
};

const EX: &str = "http://ex.org/";
const RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
const RDFS: &str = "http://www.w3.org/2000/01/rdf-schema#";

fn iri(l: &str) -> NamedNode {
    if l.starts_with("http") {
        NamedNode::new_unchecked(l)
    } else {
        NamedNode::new_unchecked(format!("{EX}{l}"))
    }
}

fn t(s: &str, p: &str, o: &str) -> Triple {
    Triple::new(iri(s), iri(p), Term::NamedNode(iri(o)))
}

fn sub() -> String {
    format!("{RDFS}subClassOf")
}

fn ty() -> String {
    format!("{RDF}type")
}

fn change(s: &Store, g: Option<&str>, add: &[Triple], del: &[Triple]) {
    let gn = match g {
        Some(g) => GraphName::NamedNode(iri(g)),
        None => GraphName::DefaultGraph,
    };
    let quad = |t: &Triple| {
        Quad::new(
            t.subject.clone(),
            t.predicate.clone(),
            t.object.clone(),
            gn.clone(),
        )
    };
    let mut txn = s.write();
    let mut labels = Default::default();
    for t in del {
        let q = txn.encode_quad(&quad(t), &mut labels).unwrap();
        txn.delete(q).unwrap();
    }
    for t in add {
        let q = txn.encode_quad(&quad(t), &mut labels).unwrap();
        txn.insert(q).unwrap();
    }
    txn.commit().unwrap();
}

fn run(s: &Store, since: Option<u64>, cache: &Cache, opts: &ReasonOptions) -> ReasonReport {
    materialize_incremental(
        s,
        &Profile::RdfsSimple,
        &Extras::default(),
        Incremental {
            since,
            cache: Some(cache),
        },
        opts,
    )
    .unwrap_or_else(|e| panic!("{e:#}"))
}

fn key(t: &Triple, g: Option<&str>) -> FactKey {
    let g = g.map(|g| Term::NamedNode(iri(g)));
    FactKey::of_terms(
        &t.subject.clone().into(),
        &t.predicate.clone().into(),
        &t.object,
        g.as_ref(),
    )
}

fn witness(ts: &[(&Triple, Option<&str>)]) -> Witness {
    Witness::new(ts.iter().map(|(t, g)| Atom::Fact(key(t, *g))).collect())
}

fn with(max: usize) -> ReasonOptions {
    ReasonOptions {
        witnesses: Some(max),
        ..Default::default()
    }
}

/// A fact with two derivations keeps both; removing one premise leaves the other, and
/// the dependents of a quad are the facts whose witnesses name it.
#[test]
fn witnesses_follow_incremental_runs() {
    let s = Store::in_memory(StoreOptions::default());
    let (a, b) = (t("i", &ty(), "A"), t("i", &ty(), "B"));
    let (ac, bc) = (t("A", &sub(), "C"), t("B", &sub(), "C"));
    change(
        &s,
        None,
        &[a.clone(), b.clone(), ac.clone(), bc.clone()],
        &[],
    );
    let cache = Cache::default();
    let r = run(&s, None, &cache, &with(8));
    let w = r.witnesses.expect("the run reports its witnesses");
    assert!(w.built && w.facts > 0 && w.truncated == 0, "{w:?}");
    let target = t("i", &ty(), "C");
    let got = cache
        .witnesses(&target)
        .unwrap()
        .expect("witnesses are kept");
    assert_eq!(got.commit, r.receipt.as_ref().unwrap().commit.seq);
    assert!(!got.annotation.truncated);
    let mut want = vec![
        witness(&[(&a, None), (&ac, None)]),
        witness(&[(&b, None), (&bc, None)]),
    ];
    want.sort();
    assert_eq!(got.annotation.witnesses, want);
    // an asserted fact that no rule derives is its own witness
    let own = cache.witnesses(&ac).unwrap().unwrap();
    assert_eq!(own.annotation.witnesses, vec![witness(&[(&ac, None)])]);
    let (_, deps) = cache.witness_dependents(&key(&a, None)).unwrap();
    assert!(deps.contains(&target), "{deps:?}");
    assert!(!deps.contains(&t("i", &ty(), "B")));

    let since = r.receipt.unwrap().commit.seq;
    change(&s, None, &[], std::slice::from_ref(&ac));
    let r = run(&s, Some(since), &cache, &with(8));
    assert_eq!(r.method, Method::Incremental, "{:?}", r.fallback);
    let w = r.witnesses.unwrap();
    assert!(!w.built, "{w:?}");
    let got = cache.witnesses(&target).unwrap().unwrap();
    assert_eq!(
        got.annotation.witnesses,
        vec![witness(&[(&b, None), (&bc, None)])]
    );
    assert!(!got.annotation.truncated);
    let (_, deps) = cache.witness_dependents(&key(&a, None)).unwrap();
    assert!(!deps.contains(&target), "{deps:?}");

    // the last support goes, and the fact with it
    let since = r.receipt.unwrap().commit.seq;
    change(&s, None, &[], std::slice::from_ref(&bc));
    let r = run(&s, Some(since), &cache, &with(8));
    assert_eq!(r.method, Method::Incremental);
    assert!(cache.witnesses(&target).unwrap().is_none());

    // and comes back with an insertion
    let since = r.receipt.unwrap().commit.seq;
    change(&s, None, std::slice::from_ref(&ac), &[]);
    run(&s, Some(since), &cache, &with(8));
    let got = cache.witnesses(&target).unwrap().unwrap();
    assert_eq!(
        got.annotation.witnesses,
        vec![witness(&[(&a, None), (&ac, None)])]
    );
}

/// A bound of 1 keeps the smaller witness and says that others may exist.
#[test]
fn a_small_bound_truncates() {
    let s = Store::in_memory(StoreOptions::default());
    let facts = [
        t("i", &ty(), "A"),
        t("i", &ty(), "B"),
        t("A", &sub(), "C"),
        t("B", &sub(), "C"),
    ];
    change(&s, None, &facts, &[]);
    let cache = Cache::default();
    let r = run(&s, None, &cache, &with(1));
    assert!(r.witnesses.unwrap().truncated > 0);
    let got = cache.witnesses(&t("i", &ty(), "C")).unwrap().unwrap();
    assert!(got.annotation.truncated);
    assert_eq!(got.annotation.witnesses.len(), 1);
    // regression (eleventh review): the count is that of the kept witnesses
    assert_eq!(got.annotation.count, 1);
}

/// Regression (eleventh review of item 416): the input scans of the witness pass count
/// in the report.
#[test]
fn witness_scans_are_reported() {
    let s = Store::in_memory(StoreOptions::default());
    change(&s, None, &[t("i", &ty(), "A"), t("A", &sub(), "C")], &[]);
    let plain = run(&s, None, &Cache::default(), &ReasonOptions::default()).base_scans;
    let with_w = run(&s, None, &Cache::default(), &with(8)).base_scans;
    assert!(with_w > plain, "{with_w} {plain}");
}

/// Without the option no witnesses are kept, and turning it on or changing the bound
/// builds them again.
#[test]
fn witnesses_are_off_by_default() {
    let s = Store::in_memory(StoreOptions::default());
    change(&s, None, &[t("i", &ty(), "A"), t("A", &sub(), "C")], &[]);
    let cache = Cache::default();
    let r = run(&s, None, &cache, &ReasonOptions::default());
    assert!(r.witnesses.is_none());
    assert!(cache.witnesses(&t("i", &ty(), "C")).unwrap().is_none());
    assert!(cache.witness_report().is_none());
    let since = r.receipt.unwrap().commit.seq;
    change(&s, None, &[t("j", &ty(), "A")], &[]);
    let r = run(&s, Some(since), &cache, &with(4));
    assert_eq!(r.method, Method::Incremental);
    assert!(r.witnesses.unwrap().built);
    assert!(cache.witnesses(&t("j", &ty(), "C")).unwrap().is_some());
    let since = r.receipt.unwrap().commit.seq;
    change(&s, None, &[t("k", &ty(), "A")], &[]);
    let r = run(&s, Some(since), &cache, &with(2));
    assert!(r.witnesses.unwrap().built, "a new bound builds again");
    let since = r.receipt.unwrap().commit.seq;
    change(&s, None, &[t("l", &ty(), "A")], &[]);
    let r = run(&s, Some(since), &cache, &ReasonOptions::default());
    assert!(r.witnesses.is_none());
    assert!(cache.witnesses(&t("l", &ty(), "C")).unwrap().is_none());
}

#[test]
fn bounds_are_checked() {
    let s = Store::in_memory(StoreOptions::default());
    let cache = Cache::default();
    for max in [0, sparkles_reasoner::MAX_WITNESSES_LIMIT + 1] {
        let e = materialize_incremental(
            &s,
            &Profile::RdfsSimple,
            &Extras::default(),
            Incremental {
                since: None,
                cache: Some(&cache),
            },
            &with(max),
        )
        .unwrap_err();
        assert!(e.to_string().contains("maxWitnesses"), "{e:#}");
    }
}

/// With two input graphs a witness names the quad of the smaller key among those that
/// hold the triple, and moves to the other graph's quad when that one goes.
#[test]
fn witnesses_name_quads_of_the_input_graphs() {
    let s = Store::in_memory(StoreOptions::default());
    let (g1, g2) = ("g1", "g2");
    let a = t("i", &ty(), "A");
    let ac = t("A", &sub(), "C");
    change(&s, Some(g1), &[a.clone(), ac.clone()], &[]);
    change(&s, Some(g2), std::slice::from_ref(&a), &[]);
    let opts = ReasonOptions {
        witnesses: Some(8),
        inputs: Inputs {
            data_graphs: vec![
                GraphRef::Named(iri(g1).into_string()),
                GraphRef::Named(iri(g2).into_string()),
            ],
            ..Default::default()
        },
        ..Default::default()
    };
    let cache = Cache::default();
    let r = run(&s, None, &cache, &opts);
    let target = t("i", &ty(), "C");
    let first = key(&a, Some(g1)).min(key(&a, Some(g2)));
    let other = key(&a, Some(g1)).max(key(&a, Some(g2)));
    let got = cache.witnesses(&target).unwrap().unwrap();
    let mut want = vec![Atom::Fact(first), Atom::Fact(key(&ac, Some(g1)))];
    want.sort();
    assert_eq!(got.annotation.witnesses, vec![Witness::new(want)]);
    // the quad of the smaller key goes, and the triple stays in the other graph
    let gone = if first == key(&a, Some(g1)) { g1 } else { g2 };
    let since = r.receipt.unwrap().commit.seq;
    change(&s, Some(gone), &[], std::slice::from_ref(&a));
    let r = run(&s, Some(since), &cache, &opts);
    assert_eq!(r.method, Method::Incremental, "{:?}", r.fallback);
    let got = cache.witnesses(&target).unwrap().unwrap();
    let mut want = vec![Atom::Fact(other), Atom::Fact(key(&ac, Some(g1)))];
    want.sort();
    assert_eq!(got.annotation.witnesses, vec![Witness::new(want)]);
    assert!(!got.annotation.truncated);
}

fn run_with(
    s: &Store,
    profile: &Profile,
    since: Option<u64>,
    cache: &Cache,
    opts: &ReasonOptions,
) -> anyhow::Result<ReasonReport> {
    materialize_incremental(
        s,
        profile,
        &Extras::default(),
        Incremental {
            since,
            cache: Some(cache),
        },
        opts,
    )
}

/// Regression (review of item 416): an asserted fact that a head action also derives has
/// supports that no instance shows, so its witnesses are truncated, as are those of every
/// asserted fact under rules with head actions.
#[test]
fn head_actions_truncate_asserted_facts() {
    let s = Store::in_memory(StoreOptions::default());
    let first = format!("{RDF}first");
    let rest = format!("{RDF}rest");
    let nil = format!("{RDF}nil");
    let facts = [
        t("s", "list", "l"),
        t("l", &first, "b"),
        t("l", &rest, &nil),
        t("s", "p", "b"),
    ];
    change(&s, None, &facts, &[]);
    let rules = Profile::Rules(format!(
        "[m: (?s <{EX}list> ?l) -> listMapAsObject(?s, <{EX}p>, ?l)]"
    ));
    let cache = Cache::default();
    let r = run_with(&s, &rules, None, &cache, &with(8)).unwrap_or_else(|e| panic!("{e:#}"));
    assert!(r.witnesses.is_some());
    let got = cache.witnesses(&t("s", "p", "b")).unwrap().unwrap();
    assert!(got.annotation.truncated, "{got:?}");
    assert!(
        got.annotation
            .witnesses
            .contains(&witness(&[(&facts[3], None)]))
    );
}

/// Regression (review of item 416): a run that does not keep witnesses, after one that
/// did, was charged for the kept witnesses before it dropped them, and failed under a
/// limit that the run without them fits.
#[test]
fn dropped_witnesses_are_not_charged() {
    let classes = ["A", "B", "C", "D", "E"];
    let mut facts: Vec<Triple> = (0..500).map(|i| t(&format!("i{i}"), &ty(), "A")).collect();
    for w in classes.windows(2) {
        facts.push(t(w[0], &sub(), w[1]));
    }
    // the peak of an incremental run without witnesses over a closure kept without them
    let plain = {
        let s = Store::in_memory(StoreOptions::default());
        change(&s, None, &facts, &[]);
        let cache = Cache::default();
        let r = run(&s, None, &cache, &ReasonOptions::default());
        change(&s, None, &[t("j", &ty(), "A")], &[]);
        let r = run(
            &s,
            Some(r.receipt.unwrap().commit.seq),
            &cache,
            &ReasonOptions::default(),
        );
        assert_eq!(r.method, Method::Incremental);
        r.peak_bytes as usize
    };
    let s = Store::in_memory(StoreOptions::default());
    change(&s, None, &facts, &[]);
    let cache = Cache::default();
    let r = run(&s, None, &cache, &with(8));
    let bytes = r.witnesses.unwrap().bytes as usize;
    assert!(bytes > plain, "{bytes} {plain}");
    change(&s, None, &[t("j", &ty(), "A")], &[]);
    let limit = ReasonOptions {
        max_memory: Some(plain + bytes / 2),
        ..Default::default()
    };
    let r = run_with(
        &s,
        &Profile::RdfsSimple,
        Some(r.receipt.unwrap().commit.seq),
        &cache,
        &limit,
    )
    .unwrap_or_else(|e| panic!("{e:#}"));
    assert_eq!(r.method, Method::Incremental, "{:?}", r.fallback);
    assert!(r.witnesses.is_none());
}

/// A run with witnesses under a limit that the run without them fits fails for their
/// memory instead of passing it.
#[test]
fn witnesses_fail_within_the_memory_limit() {
    let mut facts: Vec<Triple> = (0..500).map(|i| t(&format!("i{i}"), &ty(), "A")).collect();
    for w in ["A", "B", "C", "D", "E"].windows(2) {
        facts.push(t(w[0], &sub(), w[1]));
    }
    let s = Store::in_memory(StoreOptions::default());
    change(&s, None, &facts, &[]);
    let plain = run(&s, None, &Cache::default(), &ReasonOptions::default()).peak_bytes as usize;
    let opts = ReasonOptions {
        max_memory: Some(plain + plain / 4),
        witnesses: Some(8),
        ..Default::default()
    };
    let e = run_with(&s, &Profile::RdfsSimple, None, &Cache::default(), &opts).unwrap_err();
    assert!(
        e.downcast_ref::<sparkles_reasoner::MemoryLimitExceeded>()
            .is_some(),
        "{e:#}"
    );
}

/// Regression (second review of item 416): an update that discards witnesses, here every
/// witness of a chain whose quads move to a second input graph, kept charging their
/// memory until it finished. The working copy must release the old supports
/// even while the rollback receipt still owns the original table.
#[test]
fn discarded_witnesses_release_their_memory() {
    let (g1, g2) = ("g1", "g2");
    let n = 40;
    let mut chain: Vec<Triple> = (0..n)
        .map(|k| t(&format!("C{k}"), &sub(), &format!("C{}", k + 1)))
        .collect();
    chain.push(t("i", &ty(), "C0"));
    let opts = |max_memory| ReasonOptions {
        witnesses: Some(8),
        max_memory,
        inputs: Inputs {
            data_graphs: vec![
                GraphRef::Named(iri(g1).into_string()),
                GraphRef::Named(iri(g2).into_string()),
            ],
            ..Default::default()
        },
        ..Default::default()
    };
    let s = Store::in_memory(StoreOptions::default());
    change(&s, Some(g1), &chain, &[]);
    change(&s, Some(g2), &chain, &[]);
    use sparkles_core::sparql::pool::QueryPool;
    let pool = QueryPool::with_retained_capacity(8 << 20, 8 << 20).unwrap();
    let cache = Cache::default().with_retained_parent(Some(pool.retained_parent()));
    let r = run(&s, None, &cache, &opts(None));
    let prior = pool.domain_stats().retained_reserved as usize;
    let peak = r.peak_bytes as usize;
    let w = r.witnesses.unwrap();
    assert_eq!(w.truncated, 0, "{w:?}");
    // the quads of the smaller keys go, so that nearly every witness changes
    let gone: Vec<Triple> = chain
        .iter()
        .filter(|q| key(q, Some(g1)) < key(q, Some(g2)))
        .cloned()
        .collect();
    let keep: Vec<Triple> = chain
        .iter()
        .filter(|q| key(q, Some(g1)) > key(q, Some(g2)))
        .cloned()
        .collect();
    change(&s, Some(g1), &[], &gone);
    change(&s, Some(g2), &[], &keep);
    let r = run(
        &s,
        Some(r.receipt.unwrap().commit.seq),
        &cache,
        // The rollback receipt retains the entire previous closure. Measure
        // that reservation separately and keep the original 1.1x working limit.
        &opts(Some(prior + peak + peak / 10)),
    );
    assert_eq!(r.method, Method::Incremental, "{:?}", r.fallback);
    let got = cache
        .witnesses(&t("i", &ty(), &format!("C{n}")))
        .unwrap()
        .unwrap();
    assert!(!got.annotation.truncated);
    assert_eq!(got.annotation.witnesses.len(), 1);
    cache.clear();
    assert_eq!(pool.domain_stats().retained_reserved, 0);
}

/// Regression (twelfth review of item 416): a rule that tests for absent data can derive
/// a fact from fewer facts than the closure holds, also when its test fails now, so the
/// facts it may derive are truncated.
#[test]
fn rules_with_negation_truncate_their_heads() {
    let s = Store::in_memory(StoreOptions::default());
    let facts = [
        t("s", "marker", "yes"),
        t("s", "blocked", "yes"),
        t("s", "target", "yes"),
    ];
    change(&s, None, &facts, &[]);
    let rules = Profile::Rules(format!(
        "[n: (?s <{EX}marker> <{EX}yes>) noValue(?s <{EX}blocked> <{EX}yes>) -> (?s <{EX}target> <{EX}yes>)]"
    ));
    let cache = Cache::default();
    run_with(&s, &rules, None, &cache, &with(8)).unwrap_or_else(|e| panic!("{e:#}"));
    let got = cache.witnesses(&facts[2]).unwrap().unwrap();
    assert!(got.annotation.truncated, "{got:?}");

    let s = Store::in_memory(StoreOptions::default());
    let first = format!("{RDF}first");
    let rest = format!("{RDF}rest");
    let nil = format!("{RDF}nil");
    change(
        &s,
        None,
        &[
            t("s", "list", "l"),
            t("l", &first, "a"),
            t("l", &rest, &nil),
        ],
        &[],
    );
    let rules = Profile::Rules(format!(
        "[l: (?s <{EX}list> ?l) listNotContains(?l, <{EX}b>) -> (?s <{EX}target> <{EX}yes>)]"
    ));
    let cache = Cache::default();
    run_with(&s, &rules, None, &cache, &with(8)).unwrap_or_else(|e| panic!("{e:#}"));
    let got = cache.witnesses(&t("s", "target", "yes")).unwrap().unwrap();
    assert!(got.annotation.truncated, "{got:?}");
}

/// Regression (thirteenth review of item 416): under a program with a negation, a subset
/// of the facts can derive a competing list cell and break a list that a support reads,
/// so list-reading instances keep no witnesses and their facts are truncated.
#[test]
fn list_witnesses_under_negation_are_truncated() {
    let s = Store::in_memory(StoreOptions::default());
    let rest = format!("{RDF}rest");
    let nil = format!("{RDF}nil");
    change(
        &s,
        None,
        &[
            t("s", "marker", "yes"),
            t("s", "seed", "yes"),
            t("l", &rest, &nil),
        ],
        &[],
    );
    let rules = Profile::Rules(format!(
        "[a: (?l <{RDF}rest> <{RDF}nil>) noValue(<{EX}s> <{EX}marker> <{EX}yes>) -> (?l <{RDF}first> <{EX}bad>)]
         [b: (<{EX}s> <{EX}seed> <{EX}yes>) -> (<{EX}l> <{RDF}first> <{EX}good>)]
         [c: (?l <{RDF}first> <{EX}good>), listContains(?l, <{EX}good>) -> (<{EX}s> <{EX}target> <{EX}yes>)]"
    ));
    let cache = Cache::default();
    run_with(&s, &rules, None, &cache, &with(8)).unwrap_or_else(|e| panic!("{e:#}"));
    let got = cache.witnesses(&t("s", "target", "yes")).unwrap().unwrap();
    assert!(got.annotation.truncated, "{got:?}");
    assert!(got.annotation.witnesses.is_empty(), "{got:?}");
}

/// Regression (thirteenth review of item 416): an asserted default geometry can also be
/// derived from the feature's geometry, so with default geometries on it is truncated.
#[test]
fn asserted_default_geometries_are_truncated() {
    const GEO: &str = "http://www.opengis.net/ont/geosparql#";
    let s = Store::in_memory(StoreOptions::default());
    let has = format!("{GEO}hasGeometry");
    let default = format!("{GEO}hasDefaultGeometry");
    change(&s, None, &[t("f", &has, "g"), t("f", &default, "g")], &[]);
    let cache = Cache::default();
    let extras = Extras {
        geo_default_geometry: true,
        ..Extras::default()
    };
    materialize_incremental(
        &s,
        &Profile::RdfsSimple,
        &extras,
        Incremental {
            since: None,
            cache: Some(&cache),
        },
        &with(8),
    )
    .unwrap_or_else(|e| panic!("{e:#}"));
    let got = cache.witnesses(&t("f", &default, "g")).unwrap().unwrap();
    assert!(got.annotation.truncated, "{got:?}");
}

/// Regression (fourteenth review of item 416): a negation can let a smaller set of facts
/// derive a fact through an intermediate the closure lacks, so a program with one keeps
/// every fact truncated.
#[test]
fn negation_truncates_through_absent_intermediates() {
    let s = Store::in_memory(StoreOptions::default());
    let facts = [t("x", "a", "yes"), t("x", "b", "yes"), t("x", "d", "yes")];
    change(&s, None, &facts, &[]);
    let rules = Profile::Rules(format!(
        "[n: (?x <{EX}a> <{EX}yes>), noValue(?x <{EX}b> <{EX}yes>) -> (?x <{EX}p> <{EX}yes>)]
         [p: (?x <{EX}p> <{EX}yes>) -> (?x <{EX}t> <{EX}yes>)]
         [d: (?x <{EX}d> <{EX}yes>) -> (?x <{EX}t> <{EX}yes>)]"
    ));
    let cache = Cache::default();
    run_with(&s, &rules, None, &cache, &with(8)).unwrap_or_else(|e| panic!("{e:#}"));
    let got = cache.witnesses(&t("x", "t", "yes")).unwrap().unwrap();
    assert!(got.annotation.truncated, "{got:?}");
}

/// Regression (fourteenth review of item 416): a list that is not plain in the closure
/// can be plain in a subset of it, where a list builtin that fails now succeeds, so the
/// facts of list-reading rules are truncated while any list is tangled.
#[test]
fn tangled_lists_truncate_list_readers() {
    let s = Store::in_memory(StoreOptions::default());
    let first = format!("{RDF}first");
    let rest = format!("{RDF}rest");
    let nil = format!("{RDF}nil");
    change(
        &s,
        None,
        &[
            t("l", &first, "bad"),
            t("l", &rest, &nil),
            t("s", "seed", "yes"),
            t("s", "d", "yes"),
        ],
        &[],
    );
    let rules = Profile::Rules(format!(
        "[g: (<{EX}s> <{EX}seed> <{EX}yes>) -> (<{EX}l> <{RDF}first> <{EX}good>)]
         [c: (?l <{RDF}first> <{EX}good>), listContains(?l, <{EX}good>) -> (<{EX}s> <{EX}t> <{EX}yes>)]
         [d: (?s <{EX}d> <{EX}yes>) -> (?s <{EX}t> <{EX}yes>)]"
    ));
    let cache = Cache::default();
    run_with(&s, &rules, None, &cache, &with(8)).unwrap_or_else(|e| panic!("{e:#}"));
    let got = cache.witnesses(&t("s", "t", "yes")).unwrap().unwrap();
    assert!(got.annotation.truncated, "{got:?}");
}

/// Regression (fifteenth review of item 416): a tangled list makes the program not
/// monotone also past its readers, through facts the closure lacks, so every fact is
/// truncated.
#[test]
fn tangled_lists_truncate_through_absent_intermediates() {
    let s = Store::in_memory(StoreOptions::default());
    let first = format!("{RDF}first");
    let rest = format!("{RDF}rest");
    let nil = format!("{RDF}nil");
    change(
        &s,
        None,
        &[
            t("l", &first, "bad"),
            t("l", &rest, &nil),
            t("s", "seed", "yes"),
            t("s", "d", "yes"),
        ],
        &[],
    );
    let rules = Profile::Rules(format!(
        "[g: (<{EX}s> <{EX}seed> <{EX}yes>) -> (<{EX}l> <{RDF}first> <{EX}good>)]
         [c: (?l <{RDF}first> <{EX}good>), listContains(?l, <{EX}good>) -> (<{EX}s> <{EX}p> <{EX}yes>)]
         [p: (?s <{EX}p> <{EX}yes>) -> (?s <{EX}t> <{EX}yes>)]
         [d: (?s <{EX}d> <{EX}yes>) -> (?s <{EX}t> <{EX}yes>)]"
    ));
    let cache = Cache::default();
    run_with(&s, &rules, None, &cache, &with(8)).unwrap_or_else(|e| panic!("{e:#}"));
    assert!(cache.witnesses(&t("s", "p", "yes")).unwrap().is_none());
    let got = cache.witnesses(&t("s", "t", "yes")).unwrap().unwrap();
    assert!(got.annotation.truncated, "{got:?}");
}

/// Regression (fifteenth review of item 416): a feature with fewer geometries gains a
/// default geometry, so with default geometries on the program is not monotone: every
/// fact is truncated, and list readers keep no witnesses.
#[test]
fn default_geometries_make_programs_non_monotone() {
    const GEO: &str = "http://www.opengis.net/ont/geosparql#";
    let s = Store::in_memory(StoreOptions::default());
    let has = format!("{GEO}hasGeometry");
    let first = format!("{RDF}first");
    let rest = format!("{RDF}rest");
    let nil = format!("{RDF}nil");
    change(
        &s,
        None,
        &[
            t("f", &has, "g1"),
            t("f", &has, "g2"),
            t("l", &first, "good"),
            t("l", &rest, &nil),
        ],
        &[],
    );
    let rules = Profile::Rules(format!(
        "[c: (<{EX}f> <{GEO}hasGeometry> <{EX}g1>), (?l <{RDF}first> <{EX}good>), listContains(?l, <{EX}good>) -> (<{EX}f> <{EX}t> <{EX}yes>)]"
    ));
    let cache = Cache::default();
    let extras = Extras {
        geo_default_geometry: true,
        ..Extras::default()
    };
    materialize_incremental(
        &s,
        &rules,
        &extras,
        Incremental {
            since: None,
            cache: Some(&cache),
        },
        &with(8),
    )
    .unwrap_or_else(|e| panic!("{e:#}"));
    let got = cache.witnesses(&t("f", "t", "yes")).unwrap().unwrap();
    assert!(got.annotation.truncated, "{got:?}");
    assert!(got.annotation.witnesses.is_empty(), "{got:?}");
    let asserted = cache.witnesses(&t("f", &has, "g1")).unwrap().unwrap();
    assert!(asserted.annotation.truncated, "{asserted:?}");
}

/// Regression (sixteenth review of item 416): a deleted default geometry that comes back
/// as a synthetic one leaves no removal in the change set, so the incremental update would
/// keep witnesses that name the deleted quad through a cycle. Witnesses are built again.
#[test]
fn deleted_default_geometries_leave_no_witnesses() {
    const GEO: &str = "http://www.opengis.net/ont/geosparql#";
    let s = Store::in_memory(StoreOptions::default());
    let has = format!("{GEO}hasGeometry");
    let default = format!("{GEO}hasDefaultGeometry");
    let d = t("f", &default, "g");
    change(&s, None, &[t("f", &has, "g"), d.clone()], &[]);
    let rules = Profile::Rules(format!(
        "[d: (?f <{GEO}hasDefaultGeometry> ?g) -> (?f <{EX}p> ?g)]
         [p: (?f <{EX}p> ?g) -> (?f <{EX}q> ?g)]
         [q: (?f <{EX}q> ?g) -> (?f <{EX}p> ?g)]"
    ));
    let extras = Extras {
        geo_default_geometry: true,
        ..Extras::default()
    };
    let cache = Cache::default();
    let run = |since: Option<u64>| {
        materialize_incremental(
            &s,
            &rules,
            &extras,
            Incremental {
                since,
                cache: Some(&cache),
            },
            &with(8),
        )
        .unwrap_or_else(|e| panic!("{e:#}"))
    };
    let r = run(None);
    let since = r.receipt.unwrap().commit.seq;
    change(&s, None, &[], std::slice::from_ref(&d));
    run(Some(since));
    let dead = key(&d, None);
    for f in [t("f", "p", "g"), t("f", "q", "g")] {
        let got = cache.witnesses(&f).unwrap().unwrap();
        assert!(
            got.annotation
                .witnesses
                .iter()
                .all(|w| !w.atoms().contains(&Atom::Fact(dead))),
            "{got:?}"
        );
    }
}

#[test]
fn moving_a_blank_premise_updates_provenance_and_splitting_a_cycle_matches_fresh_closure() {
    use sparkles_core::sparql::{QueryOptions, update::update};
    let s = Store::in_memory(Default::default());
    let edit = |text: &str| {
        update(
            &s,
            &format!("PREFIX ex: <{EX}> PREFIX rdfs: <{RDFS}> {text}"),
            &QueryOptions::default(),
        )
        .unwrap();
    };
    edit(
        "INSERT DATA {
        GRAPH ex:g1 { _:i a ex:A . ex:A rdfs:subClassOf ex:B . ex:C rdfs:subClassOf ex:A }
        GRAPH ex:g2 { ex:B rdfs:subClassOf ex:C }
        GRAPH ex:hidden { ex:B rdfs:subClassOf ex:C }
    }",
    );
    let opts = ReasonOptions {
        witnesses: Some(4),
        inputs: Inputs {
            data_graphs: ["g1", "g2"]
                .map(|g| GraphRef::Named(iri(g).into_string()))
                .to_vec(),
            ..Default::default()
        },
        ..Default::default()
    };
    let cache = Cache::default();
    let first = run(&s, None, &cache, &opts);
    let fresh = || {
        sparkles_reasoner::infer(s.snapshot(), &Profile::RdfsSimple, &opts)
            .unwrap()
            .0
    };
    let original = fresh();
    let target = original
        .iter()
        .find(|t| t.subject.is_blank_node() && t.object == Term::NamedNode(iri("C")))
        .unwrap();
    let premise = Triple::new(target.subject.clone(), iri(&ty()), iri("A"));
    let old_key = key(&premise, Some("g1"));
    assert!(
        cache
            .witness_dependents(&old_key)
            .unwrap()
            .1
            .contains(target)
    );
    edit(
        "DELETE { GRAPH ex:g1 { ?i a ex:A } } INSERT { GRAPH ex:g2 { ?i a ex:A } }
          WHERE { GRAPH ex:g1 { ?i a ex:A } }",
    );
    let moved = run(&s, Some(first.receipt.unwrap().commit.seq), &cache, &opts);
    assert_eq!(moved.method, Method::Incremental, "{:?}", moved.fallback);
    let delta = moved.changes.unwrap();
    assert_eq!((delta.base_added, delta.base_removed), (0, 0));
    assert!(
        !cache
            .witness_dependents(&old_key)
            .unwrap()
            .1
            .contains(target)
    );
    assert!(
        cache
            .witness_dependents(&key(&premise, Some("g2")))
            .unwrap()
            .1
            .contains(target)
    );
    assert!(fresh().contains(target));
    edit("DELETE DATA { GRAPH ex:g2 { ex:B rdfs:subClassOf ex:C } }");
    let split = run(&s, Some(moved.receipt.unwrap().commit.seq), &cache, &opts);
    assert!(cache.witnesses(target).unwrap().is_none());
    let want = fresh();
    assert!(!want.contains(target));
    assert_eq!(split.inferred as usize, want.len());
    assert_eq!(
        super::incremental::inferred(&s),
        want.iter().map(ToString::to_string).collect()
    );
}

#[test]
fn supported_visibility_checks_records_and_alternative_witnesses() {
    use sparkles_core::access::{GraphAccess, Graphs, Preparation};
    use sparkles_core::id::Id;
    use sparkles_core::task::Control;

    for witnesses in [None, Some(8)] {
        let store = Store::in_memory(StoreOptions::default());
        change(
            &store,
            Some("reviewed"),
            &[
                t("public", &ty(), "A"),
                t("A", &sub(), "B"),
                t("B", &sub(), "C"),
                t("other", &ty(), "A"),
            ],
            &[],
        );
        change(
            &store,
            Some("agent"),
            &[t("private", &ty(), "A"), t("other", &ty(), "B")],
            &[],
        );
        let cache = Cache::default();
        let opts = ReasonOptions {
            witnesses,
            inputs: Inputs {
                data_graphs: ["reviewed", "agent"]
                    .map(|g| GraphRef::Named(iri(g).into_string()))
                    .to_vec(),
                ..Default::default()
            },
            ..Default::default()
        };
        run(&store, None, &cache, &opts);
        let snap = store.snapshot();
        let policy = GraphAccess::graphs(
            Graphs::All.without_iri(iri("agent").as_str()).supported(),
            Graphs::none(),
        );
        let id = |name: &str| snap.lookup_iri(iri(name).as_str()).unwrap();
        let graph = snap.lookup_iri(sparkles_reasoner::INFERRED_GRAPH).unwrap();
        let inferred = |name: &str| -> [Id; 4] { [id(name), id(&ty()), id("C"), graph] };
        let masked = policy.masked(&snap).unwrap();
        let prep = Preparation::new(Control::none(), 32 << 20).unwrap();
        let checked = policy.masked_controlled_read_only(&snap, &prep).unwrap();
        for subject in ["public", "private", "other"] {
            let q = inferred(subject);
            assert!(snap.contains(&q).unwrap());
            if subject != "other" || witnesses.is_some() {
                let expected = subject != "private";
                assert_eq!(
                    masked.contains(&q).unwrap(),
                    expected,
                    "{subject} {witnesses:?}"
                );
                let mut found = false;
                checked
                    .for_each_visible_quad(|quad| {
                        found |= quad == q;
                        Ok(())
                    })
                    .unwrap();
                assert_eq!(found, expected);
            }
        }
        // Protect the schema edge, leaving both the data graph and the
        // inferred predicate readable. No physical C membership may survive.
        use sparkles_core::access::{Protection, Rule, TripleRules};
        let protected = GraphAccess::with_triples(
            Graphs::All,
            Graphs::none(),
            TripleRules {
                rules: vec![Rule {
                    protection: std::sync::Arc::new(Protection {
                        name: "schema".into(),
                        predicates: Some(vec![sub()]),
                        classes: None,
                        subclasses: false,
                        graphs: Some(Graphs::All.supported()),
                        pattern: None,
                        prefixes: Default::default(),
                        hide_inferences: false,
                    }),
                    read: Graphs::none(),
                    write: Graphs::All,
                }],
                caller: Default::default(),
                limits: Default::default(),
            },
        );
        assert!(protected.masked(&masked).is_err());
        let restricted = protected.masked(&snap).unwrap();
        assert!(!restricted.contains(&inferred("public")).unwrap());
        assert!(!restricted.contains(&inferred("other")).unwrap());
        let checked = protected.masked_controlled_read_only(&snap, &prep).unwrap();
        checked
            .for_each_visible_quad(|q| {
                assert_ne!(q, inferred("public"));
                assert_ne!(q, inferred("other"));
                Ok(())
            })
            .unwrap();
        change(&store, Some("agent"), &[t("new", &ty(), "A")], &[]);
        assert!(
            !policy
                .masked(&store.snapshot())
                .unwrap()
                .contains(&inferred("public"))
                .unwrap()
        );
    }
}

fn check_hidden_swrl(witnesses: Option<usize>, ground: bool) {
    use sparkles_core::access::{GraphAccess, Graphs};
    use sparkles_core::io::{RdfFormat, Source};
    let store = Store::in_memory(StoreOptions::default());
    let body = if ground {
        ""
    } else {
        "[ a swrl:ClassAtom ; swrl:classPredicate :A ; swrl:argument1 :a ]"
    };
    let data = format!(
        r#"
        @prefix : <http://ex.org/> .
        @prefix swrl: <http://www.w3.org/2003/11/swrl#> .
        @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
        :a a :A . :B rdfs:subClassOf :C . :A rdfs:subClassOf :Public .
        :agent {{
            :rule a swrl:Imp ; swrl:body ( {body} ) ;
                swrl:head ( [ a swrl:ClassAtom ; swrl:classPredicate :B ; swrl:argument1 :a ] ) .
        }}
    "#
    );
    store
        .load(&[Source::from_bytes(data.into_bytes(), RdfFormat::TriG, None)])
        .unwrap();
    let cache = Cache::default();
    let opts = ReasonOptions {
        witnesses,
        inputs: Inputs {
            data_graphs: vec![
                GraphRef::Default,
                GraphRef::Named(iri("agent").into_string()),
            ],
            ..Default::default()
        },
        ..Default::default()
    };
    materialize_incremental(
        &store,
        &Profile::OwlRl,
        &Extras::default(),
        Incremental {
            since: None,
            cache: Some(&cache),
        },
        &opts,
    )
    .unwrap();
    let snap = store.snapshot();
    let policy = |graphs: Graphs| {
        GraphAccess::graphs(graphs.supported(), Graphs::none())
            .masked(&snap)
            .unwrap()
    };
    let restricted = policy(Graphs::All.without_iri(iri("agent").as_str()));
    let visible = policy(Graphs::All);
    let id = |name: &str| snap.lookup_iri(iri(name).as_str()).unwrap();
    let graph = snap.lookup_iri(sparkles_reasoner::INFERRED_GRAPH).unwrap();
    let seen = |s: &sparkles_core::store::Snapshot| {
        ["B", "C", "Public"]
            .map(|class| s.contains(&[id("a"), id(&ty()), id(class), graph]).unwrap())
    };
    assert_eq!(seen(&snap), [true, true, true]);
    assert_eq!(seen(&visible), [true, true, true]);
    assert_eq!(seen(&restricted), [false, false, true]);

    // The Imp itself remains visible. Hiding just a list cell also
    // prevents the rule from authorizing its own conclusions.
    use sparkles_core::access::{Protection, Rule, TripleRules};
    let protected = GraphAccess::with_triples(
        Graphs::All,
        Graphs::none(),
        TripleRules {
            rules: vec![Rule {
                protection: std::sync::Arc::new(Protection {
                    name: "rule-list".into(),
                    predicates: Some(vec![format!("{RDF}first")]),
                    classes: None,
                    subclasses: false,
                    graphs: Some(Graphs::All.supported()),
                    pattern: None,
                    prefixes: Default::default(),
                    hide_inferences: false,
                }),
                read: Graphs::none(),
                write: Graphs::All,
            }],
            caller: Default::default(),
            limits: Default::default(),
        },
    );
    assert_eq!(
        seen(&protected.masked(&snap).unwrap()),
        [false, false, true]
    );
}

#[test]
fn review_swrl_compact() {
    check_hidden_swrl(None, false);
}
#[test]
fn review_swrl_witnesses() {
    check_hidden_swrl(Some(8), false);
}
#[test]
fn review_swrl_ground_compact() {
    check_hidden_swrl(None, true);
}
#[test]
fn review_swrl_ground_witnesses() {
    check_hidden_swrl(Some(8), true);
}

fn replace_rule(store: &Store, predicate: &str, cache: Option<&Cache>) {
    let profile = Profile::Rules(format!(
        "@prefix ex: <http://ex.org/>. [r: (?x ex:{predicate} ?y) -> (?x ex:result ?y)]"
    ));
    let opts = ReasonOptions {
        inputs: Inputs {
            data_graphs: vec![
                GraphRef::Default,
                GraphRef::Named(iri("agent").into_string()),
            ],
            ..Default::default()
        },
        ..Default::default()
    };
    materialize_incremental(
        store,
        &profile,
        &Extras::default(),
        Incremental { since: None, cache },
        &opts,
    )
    .unwrap();
}

#[test]
fn review_mask_follows_proof_replacement_at_the_same_commit() {
    check_proof_replacement(false);
}

#[test]
fn older_cached_publication_cannot_overtake_an_uncached_writer() {
    check_proof_replacement(true);
}

fn check_proof_replacement(delay_public_writer: bool) {
    use sparkles_core::access::{GraphAccess, Graphs, Preparation};
    use sparkles_core::task::Control;
    use std::sync::Arc;
    let store = Arc::new(Store::in_memory(StoreOptions::default()));
    change(&store, None, &[t("a", "public", "b")], &[]);
    change(&store, Some("agent"), &[t("a", "hidden", "b")], &[]);
    let cache = Cache::default();
    let replace = |predicate: &str, cache: Option<&Cache>| replace_rule(&store, predicate, cache);
    replace("public", Some(&cache));
    let snap = store.snapshot();
    let id = |name: &str| snap.lookup_iri(iri(name).as_str()).unwrap();
    let q = [
        id("a"),
        id("result"),
        id("b"),
        snap.lookup_iri(sparkles_reasoner::INFERRED_GRAPH).unwrap(),
    ];
    let policy = GraphAccess::graphs(
        Graphs::All.without_iri(iri("agent").as_str()).supported(),
        Graphs::none(),
    );
    let prep = Preparation::new(Control::none(), 32 << 20).unwrap();
    let masks = || {
        (
            policy.masked(&snap).unwrap(),
            policy.masked_controlled_read_only(&snap, &prep).unwrap(),
        )
    };
    let seen = |view: &sparkles_core::access::PreparedView| {
        let mut found = false;
        view.for_each_visible_quad(|row| {
            found |= row == q;
            Ok(())
        })
        .unwrap();
        found
    };
    let (old, old_checked) = masks();
    assert!(old.contains(&q).unwrap() && seen(&old_checked));
    replace("hidden", Some(&cache));
    assert_eq!(snap.commit, store.snapshot().commit);
    let (new, new_checked) = masks();
    assert_eq!(
        (new.contains(&q).unwrap(), seen(&new_checked)),
        (false, false)
    );
    assert!(policy.masked(&old).is_err());
    assert!(policy.masked_controlled_read_only(&old, &prep).is_err());
    replace("public", Some(&cache));
    let (live, live_checked) = masks();
    assert!(live.contains(&q).unwrap() && seen(&live_checked));
    // A second materializer need not own the old cache. Its no-op RDF
    // commit still replaces the rule program that justified this result.
    let delayed_cache = Cache::default();
    if delay_public_writer {
        // Park the older writer between releasing the lock and publishing
        // its proofs until the newer uncached writer has fully returned.
        let other = store.clone();
        let ran = Arc::new(std::sync::OnceLock::new());
        let finished = ran.clone();
        sparkles_reasoner::test_set_post_commit_hook(Some(Arc::new(move || {
            let other = other.clone();
            std::thread::spawn(move || replace_rule(&other, "hidden", None))
                .join()
                .unwrap();
            finished.set(()).unwrap();
        })));
        replace("public", Some(&delayed_cache));
        sparkles_reasoner::test_set_post_commit_hook(None);
        assert!(ran.get().is_some());
    } else {
        replace("hidden", None);
    }
    assert_eq!(snap.commit, store.snapshot().commit);
    assert!(cache.kept().is_some());
    let (uncached, uncached_checked) = masks();
    assert_eq!(
        (uncached.contains(&q).unwrap(), seen(&uncached_checked)),
        (false, false)
    );
    assert!(policy.masked(&live).is_err());
    assert!(policy.masked_controlled_read_only(&live, &prep).is_err());

    replace("public", Some(&cache));
    let (restored, restored_checked) = masks();
    assert!(restored.contains(&q).unwrap() && seen(&restored_checked));
    cache.clear();
    let (cleared, cleared_checked) = masks();
    assert!(!cleared.contains(&q).unwrap() && !seen(&cleared_checked));
}

#[test]
fn witness_growth_refusal_restores_default_incremental_proof_registration() {
    use sparkles_budget::{MemoryDomain, ParentRefused, Scope};
    use sparkles_core::access::{GraphAccess, Graphs};
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    let store = Store::in_memory(StoreOptions::default());
    let mut facts: Vec<_> = (0..512).map(|i| t(&format!("i{i}"), &ty(), "A")).collect();
    facts.push(t("A", &sub(), "B"));
    change(&store, None, &facts, &[]);
    let cache = Cache::default();
    let first = run(&store, None, &cache, &ReasonOptions::default());
    let since = first.receipt.unwrap().commit.seq;
    let kept = cache.kept().unwrap();
    let snap = store.snapshot();
    let q = ["i0", &ty(), "B"].map(|name| snap.lookup_iri(iri(name).as_str()).unwrap());
    let inferred = [
        q[0],
        q[1],
        q[2],
        snap.lookup_iri(sparkles_reasoner::INFERRED_GRAPH).unwrap(),
    ];
    let visible = || {
        let policy = GraphAccess::graphs(Graphs::All.supported(), Graphs::none());
        policy.masked(&snap).unwrap().contains(&inferred).unwrap()
    };
    assert!(visible());

    // Keep admission open until the ordinary incremental API reaches the
    // witness pass. Refuse subsequent growth without requesting cancellation,
    // parity checks, strict maintenance or memory fallback.
    let growing = Arc::new(AtomicBool::new(false));
    let flag = growing.clone();
    let parent = MemoryDomain::new().parent(
        move |requested| {
            if flag.load(Ordering::SeqCst) {
                Err(ParentRefused::Limit {
                    limit: 0,
                    requested,
                    scope: Scope::Work,
                })
            } else {
                Ok(())
            }
        },
        |_| {},
    );
    let flag = growing.clone();
    let opts = ReasonOptions {
        progress: Some(Arc::new(move |_, stage| {
            if stage == "updating witnesses" {
                flag.store(true, Ordering::SeqCst);
            }
        })),
        memory_parent: Some(parent),
        ..with(8)
    };
    let err = run_with(&store, &Profile::RdfsSimple, Some(since), &cache, &opts).unwrap_err();
    assert!(growing.load(Ordering::SeqCst), "{err:#}");
    assert!(
        err.chain().any(|e| matches!(
            e.downcast_ref::<ParentRefused>(),
            Some(ParentRefused::Limit {
                scope: Scope::Work,
                ..
            })
        )),
        "{err:#}"
    );
    assert_eq!(cache.kept(), Some(kept));
    assert!(visible());
}

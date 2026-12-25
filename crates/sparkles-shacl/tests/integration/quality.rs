//! The quality record of a SHACL guard: the commits that introduced its results.

use super::incremental::config;
use sparkles_core::guard::config::BaselinePolicy;
use sparkles_core::guard::quality::{GapReason, SHACL_FILE, Timeline, TimelineRange};
use sparkles_core::guard::{GuardMode, WriteOptions};
use sparkles_core::sparql::QueryOptions;
use sparkles_core::sparql::update::update;
use sparkles_core::store::{Store, StoreOptions};
use sparkles_shacl::guard::{self, SetOutcome, ShaclGuard};
use std::path::Path;
use std::sync::Arc;

const SHAPES: &str = r#"
@prefix sh: <http://www.w3.org/ns/shacl#> . @prefix ex: <http://ex.org/> .
ex:PersonShape a sh:NodeShape ; sh:targetClass ex:Person ;
  sh:property [ sh:path ex:name ; sh:minCount 1 ] .
"#;
/// The same constraint in a shape without a name.
const ANONYMOUS: &str = r#"
@prefix sh: <http://www.w3.org/ns/shacl#> . @prefix ex: <http://ex.org/> .
[] a sh:NodeShape ; sh:targetClass ex:Person ;
  sh:property [ sh:path ex:name ; sh:minCount 1 ] .
"#;
/// A constraint that is validated for every target after each write.
const GLOBAL: &str = r#"
@prefix sh: <http://www.w3.org/ns/shacl#> . @prefix ex: <http://ex.org/> .
ex:Unique a sh:NodeShape ; sh:targetClass ex:Person ;
  sh:sparql [ sh:select """SELECT DISTINCT $this ?value WHERE {
    $this <http://ex.org/name> ?value . ?other <http://ex.org/name> ?value
    FILTER (?other != $this) }""" ] .
"#;

fn upd(s: &Store, u: &str) -> u64 {
    write(s, u, false)
}

fn write(s: &Store, u: &str, bypass: bool) -> u64 {
    let o = QueryOptions {
        write: WriteOptions {
            bypass_validation: bypass,
            ..Default::default()
        },
        ..Default::default()
    };
    update(s, &format!("PREFIX ex: <http://ex.org/> {u}"), &o).unwrap();
    s.head_commit().seq
}

fn enable(s: &Store, shapes: &str) -> Arc<ShaclGuard> {
    set(s, config(GuardMode::Warn, BaselinePolicy::Strict, shapes))
}

fn set(s: &Store, c: guard::ValidationConfig) -> Arc<ShaclGuard> {
    match guard::set_config(s, Some(c)).unwrap() {
        SetOutcome::Installed(g, _) => g,
        _ => panic!("not installed"),
    }
}

fn timeline(g: &ShaclGuard) -> Timeline {
    let r = TimelineRange {
        from: 0,
        to: u64::MAX,
        limit: 1000,
        keys: true,
    };
    let q = g.quality().unwrap();
    q.reader().unwrap().timeline(&r, &|| Ok(())).unwrap()
}

/// The focus nodes of the results at the head, with their introducing commits.
fn since(g: &ShaclGuard, head: u64) -> Vec<(String, Option<u64>)> {
    let r = g.quality().unwrap().head(head, |_| true).unwrap();
    let mut v: Vec<_> = r
        .expect("recorded")
        .results
        .unwrap()
        .into_iter()
        .map(|(_, t)| (t.focus.replace("http://ex.org/", ""), t.since))
        .collect();
    v.sort();
    v
}

fn at(name: &str, commit: Option<u64>) -> (String, Option<u64>) {
    (format!("<{name}>"), commit)
}

/// A1, A2 and A3.
#[test]
fn a_write_records_what_it_introduced_and_resolved() {
    let s = Store::in_memory(StoreOptions::default());
    let g = enable(&s, SHAPES);
    let two = upd(
        &s,
        "INSERT DATA { ex:a a ex:Person . ex:b a ex:Person . ex:c a ex:Person }",
    );
    let three = upd(&s, "INSERT DATA { ex:a ex:name \"A\" }");
    let t = timeline(&g);
    let last = &t.entries[t.entries.len() - 2..];
    assert_eq!(
        (last[0].commit, last[0].totals.unwrap().violation),
        (two, 3)
    );
    assert_eq!(last[0].introduced.len(), 3);
    let group = &last[0].by_group[0].0;
    assert_eq!(group.shape, "http://ex.org/PersonShape");
    assert_eq!(
        group.component,
        "http://www.w3.org/ns/shacl#MinCountConstraintComponent"
    );
    assert_eq!(group.path.as_deref(), Some("http://ex.org/name"));
    assert_eq!(
        (last[1].commit, last[1].totals.unwrap().violation),
        (three, 2)
    );
    assert_eq!((last[1].introduced.len(), last[1].resolved.len()), (0, 1));
    assert_eq!(since(&g, three), [at("b", Some(two)), at("c", Some(two))]);
}

/// The keys of anonymous shapes do not depend on the labels a parse gives them.
#[test]
fn keys_are_stable_across_restarts() {
    for shapes in [SHAPES, ANONYMOUS, GLOBAL] {
        let dir = tempfile::tempdir().unwrap();
        let open = || Store::open(dir.path(), StoreOptions::default()).unwrap();
        let person = |n: &str| format!("INSERT DATA {{ ex:{n} a ex:Person }}");
        let named = |n: &str| format!("INSERT DATA {{ ex:{n} a ex:Person ; ex:name \"N\" }}");
        let bad = |n: &str| {
            if shapes == GLOBAL {
                named(n)
            } else {
                person(n)
            }
        };
        let (one, two) = {
            let s = open();
            upd(&s, &bad("a"));
            enable(&s, shapes);
            let one = upd(&s, &bad("b"));
            (one, one + 1)
        };
        let s = open();
        let g = guard::install(&s).unwrap().unwrap();
        assert!(g.quality().unwrap().knows(one));
        assert_eq!(upd(&s, &bad("c")), two);
        let old = if shapes == GLOBAL { Some(one) } else { None };
        // with GLOBAL, b made a a result too
        assert_eq!(
            since(&g, two),
            [at("a", old), at("b", Some(one)), at("c", Some(two))],
            "{shapes}"
        );
        let e = timeline(&g).entries.pop().unwrap();
        assert_eq!((e.introduced_count, e.resolved_count), (Some(1), Some(0)));
    }
}

/// A5.
#[test]
fn a_bypassed_write_is_a_gap_and_the_next_one_compares_across_it() {
    let s = Store::in_memory(StoreOptions::default());
    let g = enable(&s, SHAPES);
    let one = upd(&s, "INSERT DATA { ex:a a ex:Person }");
    let two = write(&s, "INSERT DATA { ex:b a ex:Person }", true);
    let three = upd(&s, "INSERT DATA { ex:c a ex:Person }");
    let t = timeline(&g);
    let n = t.entries.len();
    assert_eq!(t.entries[n - 2].commit, two);
    assert_eq!(t.entries[n - 2].gap, Some(GapReason::Bypassed));
    assert_eq!(t.entries[n - 1].base, Some(one));
    assert_eq!(t.entries[n - 1].introduced_count, Some(2));
    assert_eq!(
        since(&g, three),
        [
            at("a", Some(one)),
            at("b", Some(three)),
            at("c", Some(three))
        ]
    );
}

#[test]
fn a_past_state_validates_to_the_recorded_keys() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path(), StoreOptions::default()).unwrap();
    let g = enable(&s, SHAPES);
    let one = upd(&s, "INSERT DATA { ex:a a ex:Person . ex:b a ex:Person }");
    upd(&s, "INSERT DATA { ex:a ex:name \"A\" }");
    let snap = s
        .snapshot_at(
            &sparkles_core::history::At::Commit(one),
            &Default::default(),
        )
        .unwrap()
        .0;
    let keys = |focus: Option<&[oxrdf::Term]>| {
        let (rs, _) = g
            .quality_results(&snap, focus, &WriteOptions::default())
            .unwrap();
        let mut v: Vec<u128> = rs.iter().map(|r| r.key).collect();
        v.sort_unstable();
        v
    };
    let mut recorded: Vec<u128> = g
        .quality()
        .unwrap()
        .reader()
        .unwrap()
        .results_at(one, &|| Ok(()))
        .unwrap()
        .unwrap()
        .results
        .unwrap()
        .iter()
        .map(|(k, _)| *k)
        .collect();
    recorded.sort_unstable();
    assert_eq!(keys(None), recorded);
    let a = oxrdf::NamedNode::new_unchecked("http://ex.org/a").into();
    assert_eq!(keys(Some(&[a])).len(), 1);
}

#[test]
fn the_record_follows_the_configuration() {
    let dir = tempfile::tempdir().unwrap();
    let file = |p: &Path| p.join(SHACL_FILE).exists();
    let s = Store::open(dir.path(), StoreOptions::default()).unwrap();
    let g = enable(&s, SHAPES);
    let one = upd(&s, "INSERT DATA { ex:a a ex:Person }");
    assert!(file(dir.path()) && g.quality().unwrap().knows(one));
    // the same shapes in another mode keep the record and its commits
    let mut c = config(GuardMode::Reject, BaselinePolicy::Grandfather, SHAPES);
    let g = set(&s, c.clone());
    assert_eq!(since(&g, one), [at("a", Some(one))]);
    // no record
    c.record = false;
    assert!(set(&s, c).quality().is_none());
    let text = std::fs::read_to_string(dir.path().join("validation.json")).unwrap();
    assert!(text.contains("\"record\": false"));
    guard::set_config(&s, None).unwrap();
    assert!(!file(dir.path()));
}

#[test]
fn a_dry_run_records_nothing() {
    let s = Store::in_memory(StoreOptions::default());
    let g = enable(&s, SHAPES);
    let one = upd(&s, "INSERT DATA { ex:a a ex:Person }");
    let n = timeline(&g).entries.len();
    let o = QueryOptions {
        write: WriteOptions {
            dry_run: Some(Default::default()),
            ..Default::default()
        },
        ..Default::default()
    };
    let r = update(
        &s,
        "INSERT DATA { <http://ex.org/b> a <http://ex.org/Person> }",
        &o,
    );
    assert!(r.is_err());
    assert!(g.quality().unwrap().knows(one));
    assert_eq!(timeline(&g).entries.len(), n);
}

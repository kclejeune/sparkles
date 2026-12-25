//! Ordered results in the runtime (spec F13 §4.4): reads at past commits in their order,
//! merged and resumed positioned diffs, and the moves of an evaluation from scratch.

use super::live::{LiveEvent, LiveOptions, LiveRow};
use super::runtime::{OpenHost, Runtime, RuntimeOptions};
use super::views::ViewDef;
use oxrdf::Term;
use rand::rngs::StdRng;
use rand::{RngExt, SeedableRng};
use sparkles_core::sparql::viewsvc::ViewRead;
use sparkles_core::sparql::{self, QueryOptions};
use sparkles_core::store::{Snapshot, Store, StoreOptions};
use std::sync::Arc;

const PREFIX: &str = "PREFIX : <http://ex/> ";

/// Queries whose order leaves no ties, so that the engine's answer is the only one.
const TOTAL: [&str; 5] = [
    "SELECT ?s ?v WHERE { ?s :v ?v } ORDER BY ?v ?s LIMIT 6",
    "SELECT ?v WHERE { ?s :v ?v } ORDER BY DESC(?v) ?s LIMIT 5 OFFSET 3",
    "SELECT ?s ?v WHERE { ?s :v ?v } ORDER BY ?v ?s",
    "SELECT DISTINCT ?v WHERE { ?s :v ?v } ORDER BY ?s ?v LIMIT 4",
    "SELECT ?s WHERE { ?s :v ?v } ORDER BY DESC(EXISTS { ?s :q ?y }) ?v ?s LIMIT 7",
];

fn q(text: &str) -> String {
    format!("{PREFIX}{text}")
}

fn show(row: &[Option<Term>]) -> String {
    row.iter()
        .map(|t| t.as_ref().map_or("UNDEF".into(), Term::to_string))
        .collect::<Vec<_>>()
        .join(" ")
}

fn copies<'a>(rows: impl Iterator<Item = (&'a [Option<Term>], u64)>) -> Vec<String> {
    rows.flat_map(|(r, n)| std::iter::repeat_n(show(r), n as usize))
        .collect()
}

fn answer(snap: Arc<Snapshot>, text: &str, views: Option<Arc<Runtime>>) -> Vec<String> {
    let o = QueryOptions {
        no_cache: true,
        views: views.map(|v| v as _),
        ..Default::default()
    };
    let r = sparql::query(snap, &q(text), &o).expect("query");
    r.test_application_rows().iter().map(|r| show(r)).collect()
}

fn runtime(s: &Store) -> Arc<Runtime> {
    let rt = Runtime::open(None, s.dataset_id(), RuntimeOptions::default());
    rt.set_host(Arc::new(OpenHost));
    rt
}

/// One random commit over about thirty subjects.
fn change(s: &Store, rng: &mut StdRng) {
    let mut text = String::new();
    for _ in 0..rng.random_range(1..4) {
        let i = rng.random_range(0..30u32);
        let v = rng.random_range(0..12);
        text += &match rng.random_range(0..5) {
            0 | 1 => format!("DELETE WHERE {{ :s{i} :v ?o }} ; INSERT DATA {{ :s{i} :v {v} }} ; "),
            2 => format!("INSERT DATA {{ :s{i} :v {v} }} ; "),
            3 => format!("DELETE WHERE {{ :s{i} :v ?o }} ; "),
            _ => format!("INSERT DATA {{ :s{i} :q {v} }} ; "),
        };
    }
    text += "INSERT DATA { :clock :tick [] }";
    sparql::update::update(s, &q(&text), &QueryOptions::default()).expect("update");
}

fn read_at(at: u64) -> ViewRead<'static> {
    ViewRead {
        name: "v",
        at,
        snap: None,
        allow_stale: false,
        caller: None,
        deadline: None,
        aggregate_errors: None,
        memory_parent: None,
        memory_pool: None,
        max_memory_bytes: None,
    }
}

/// A view that keeps commits reads each of them in the order of its commit, whole, in
/// chunks and through `SERVICE view:read`.
#[test]
fn reads_at_past_commits_keep_the_order() {
    for text in TOTAL {
        let mut rng = StdRng::seed_from_u64(1295);
        let s = Store::in_memory(StoreOptions::default());
        let rt = runtime(&s);
        change(&s, &mut rng);
        let mut def = ViewDef::table(q(text));
        def.keep_commits = 64;
        rt.put(&s, "v", def).unwrap();
        rt.round(&s);
        let mut seen: Vec<(Arc<Snapshot>, Vec<String>)> = Vec::new();
        for n in 0..50 {
            change(&s, &mut rng);
            let snap = s.snapshot();
            seen.push((snap.clone(), answer(snap, text, None)));
            if n % 7 != 3 {
                continue;
            }
            rt.round(&s);
            for (snap, want) in &seen {
                let what = format!("{text} at {} of {}", snap.commit, s.snapshot().commit);
                let rows = rt.read(&read_at(snap.commit)).expect("a past read");
                let got = copies(rows.rows.iter().map(|(r, w)| (&r[..], *w as u64)));
                assert_eq!(&got, want, "{what}");
                let mut chunked = Vec::new();
                for chunk in rt.read_chunks(&read_at(snap.commit), 2).expect("chunks") {
                    let chunk = chunk.expect("a chunk");
                    assert!(chunk.rows.len() <= 2);
                    chunked.extend(copies(chunk.rows.iter().map(|(r, w)| (&r[..], *w as u64))));
                }
                assert_eq!(&chunked, want, "{what} in chunks");
                let columns = if text.contains("?s ?v WHERE") {
                    "?s, ?v"
                } else if text.starts_with("SELECT ?s") {
                    "?s"
                } else {
                    "?v"
                };
                let service = format!(
                    "PREFIX view: <urn:x-sparkles:view#> SELECT {} WHERE {{ SERVICE view:read \
                     {{ [] view:name \"v\" ; view:bind {columns} }} }}",
                    columns.replace(',', "")
                );
                let got = answer(snap.clone(), &service, Some(rt.clone()));
                assert_eq!(&got, want, "{what} through SERVICE");
            }
        }
    }
}

/// A subscriber's copy of an ordered result.
#[derive(Clone, Default)]
struct Client {
    rows: Vec<String>,
    commit: u64,
}

impl Client {
    fn apply(&mut self, e: &LiveEvent) {
        match e {
            LiveEvent::Snapshot { rows, commit, .. } => {
                self.rows = copies(rows.iter().map(|r| (&r.terms[..], r.count)));
                self.commit = *commit;
                let mut at = 0;
                for r in rows.iter() {
                    assert_eq!(r.position, Some(at));
                    at += r.count;
                }
            }
            LiveEvent::Diff {
                removed,
                added,
                from,
                commit,
            } => {
                assert_eq!(self.commit, *from);
                let each = |rows: &[LiveRow]| {
                    let mut v: Vec<(usize, String)> = rows
                        .iter()
                        .flat_map(|r| {
                            let at = r.position.expect("a position");
                            (0..r.count).map(move |k| ((at + k) as usize, show(&r.terms)))
                        })
                        .collect();
                    v.sort();
                    v
                };
                for (at, row) in each(removed).into_iter().rev() {
                    assert_eq!(self.rows.remove(at), row);
                }
                for (at, row) in each(added) {
                    self.rows.insert(at, row);
                }
                self.commit = *commit;
            }
            other => panic!("{other:?}"),
        }
    }
}

/// Positioned events merge into one with the effect of each in turn, from a snapshot on
/// and between diffs, whatever way they are grouped.
#[test]
fn merged_positioned_events_match_a_client_that_applies_each() {
    let ties = "SELECT ?v WHERE { ?s :v ?v } ORDER BY (?v / 4) LIMIT 9 OFFSET 1";
    for text in TOTAL.into_iter().chain([ties]) {
        let mut rng = StdRng::seed_from_u64(1296);
        let s = Store::in_memory(StoreOptions::default());
        let rt = runtime(&s);
        change(&s, &mut rng);
        let live = rt
            .live(&s, &q(text), None, &LiveOptions::default())
            .unwrap();
        let mut events = vec![live.try_next().expect("a snapshot")];
        for _ in 0..60 {
            change(&s, &mut rng);
            rt.round(&s);
            events.extend(live.try_next());
        }
        assert!(events.len() > 10, "{text}");
        let mut states = vec![Client::default()];
        for e in &events {
            let mut c = states.last().unwrap().clone();
            c.apply(e);
            states.push(c);
        }
        for _ in 0..200 {
            let from = rng.random_range(0..events.len());
            let to = (from + rng.random_range(1..8)).min(events.len());
            let merged = events[from + 1..to]
                .iter()
                .fold(events[from].clone(), |a, b| {
                    a.merge(b).expect("consecutive events merge")
                });
            let mut c = states[from].clone();
            c.apply(&merged);
            assert_eq!(c.rows, states[to].rows, "{text} {from}..{to}");
            assert_eq!(c.commit, states[to].commit);
        }
        assert!(events[1].merge(&events[1]).is_none(), "not consecutive");
    }
}

/// A subscriber that names the order of its rows resumes with one positioned diff, also
/// when `ORDER BY` leaves ties, and another order gives it a reset.
#[test]
fn a_resume_in_the_same_order_sends_a_positioned_diff() {
    let text = "SELECT ?s ?v WHERE { ?s :v ?v } ORDER BY (?v > 5) LIMIT 12";
    let mut rng = StdRng::seed_from_u64(5);
    let s = Store::in_memory(StoreOptions::default());
    let rt = runtime(&s);
    change(&s, &mut rng);
    let live = rt
        .live(&s, &q(text), None, &LiveOptions::default())
        .unwrap();
    let mut steady = Client::default();
    let mut away = Client::default();
    let first = live.try_next().expect("a snapshot");
    steady.apply(&first);
    away.apply(&first);
    let order = live.order().expect("an order");
    let resume = |after, order| {
        let o = LiveOptions {
            after: Some(after),
            order,
            ..Default::default()
        };
        rt.live(&s, &q(text), None, &o).unwrap()
    };
    let mut diffs = 0;
    for n in 0..60 {
        change(&s, &mut rng);
        rt.round(&s);
        while let Some(e) = live.try_next() {
            steady.apply(&e);
        }
        assert_eq!(live.order(), Some(order), "passes keep the order");
        if n % 5 == 4 {
            let again = resume(away.commit, Some(order));
            assert_eq!(again.order(), Some(order));
            if let Some(e) = again.try_next() {
                assert!(matches!(e, LiveEvent::Diff { .. }), "{e:?}");
                diffs += 1;
                away.apply(&e);
            }
            assert_eq!(away.rows, steady.rows, "step {n}");
        }
    }
    assert!(diffs > 5);
    for other in [None, Some(order ^ 1)] {
        assert!(matches!(
            resume(away.commit, other).try_next(),
            Some(LiveEvent::Snapshot { reset: true, .. })
        ));
    }
}

//! Ordered windows (spec F13 §4.4, item 419): the maintained window against the model of
//! the data, its positions against a client that applies the moves, and its refills.

use super::circuit::{Advance, Circuit, DeltaSet};
use super::compile::compile;
use super::ops::Op;
use oxrdf::Term;
use rand::rngs::StdRng;
use rand::{RngExt, SeedableRng};
use sparkles_core::sparql::{self, QueryOptions};
use sparkles_core::store::{Store, StoreOptions};
use sparkles_core::task::Control;
use std::collections::BTreeMap;

const PREFIX: &str = "PREFIX : <http://ex/> ";
const INT: &str = "http://www.w3.org/2001/XMLSchema#integer";

fn canon(t: &Option<Term>) -> String {
    match t {
        None => "UNDEF".into(),
        Some(Term::NamedNode(n)) => n.as_str().trim_start_matches("http://ex/").to_string(),
        Some(Term::Literal(l)) => l.value().to_string(),
        Some(t) => t.to_string(),
    }
}

fn upd(s: &Store, u: &str) {
    sparkles_core::sparql::update::update(s, &format!("{PREFIX}{u}"), &QueryOptions::default())
        .expect("update");
}

fn circuit(store: &Store, q: &str) -> Circuit {
    let parsed = sparql::parse_query(&format!("{PREFIX}{q}"), None, &[]).expect("parse");
    let mut c = Circuit::new(compile(&parsed, None).expect("compile"), None);
    c.build(store.snapshot(), &Control::none()).expect("build");
    c
}

fn step(store: &Store, c: &mut Circuit) {
    let d = DeltaSet::read(store, c.applied, &Control::none());
    let a = c.advance(&d, &Control::none()).expect("advance");
    assert!(!matches!(a, Advance::Reset(_)), "a pass reset");
}

/// The window's rows in order, one string per copy.
fn window(c: &Circuit) -> Vec<String> {
    let rows = c.ordered_rows().expect("an ordered window");
    let mut out = Vec::new();
    for (r, n) in rows {
        assert!(n > 0, "a window row without copies");
        let s = r.iter().map(canon).collect::<Vec<_>>().join(" ");
        for _ in 0..n {
            out.push(s.clone());
        }
    }
    // the result's multiset is the window's
    let mut a = out.clone();
    a.sort();
    let mut b = Vec::new();
    for (r, w) in c.result.iter() {
        let s = c.decode_rows(&[(r.clone(), w)])[0]
            .0
            .iter()
            .map(canon)
            .collect::<Vec<_>>()
            .join(" ");
        for _ in 0..w {
            b.push(s.clone());
        }
    }
    b.sort();
    assert_eq!(a, b, "the result is the window's rows");
    out
}

/// A client's copy of the window, updated by the moves of each pass.
fn apply_moves(client: &mut Vec<String>, c: &Circuit) {
    let Some((removed, added)) = c.moves() else {
        return;
    };
    let text = |t: &[Option<Term>]| t.iter().map(canon).collect::<Vec<_>>().join(" ");
    let mut gone: Vec<(u64, String)> = Vec::new();
    for (p, t, n) in &removed {
        for i in 0..*n {
            gone.push((p + i, text(t)));
        }
    }
    gone.sort_by_key(|g| std::cmp::Reverse(g.0));
    for (p, t) in gone {
        assert_eq!(client[p as usize], t, "a removed row at its old position");
        client.remove(p as usize);
    }
    let mut came: Vec<(u64, String)> = Vec::new();
    for (p, t, n) in &added {
        for i in 0..*n {
            came.push((p + i, text(t)));
        }
    }
    came.sort();
    for (p, t) in came {
        client.insert(p as usize, t);
    }
}

/// Check a window against the whole input in order, `full`, as (key, row) pairs: the
/// keys position by position, and the rows of each key, exactly for keys inside the
/// window and as a subset of the key's rows at its edges, where SPARQL leaves the order
/// of ties open.
fn check_window(
    got: &[String],
    full: &[(String, String)],
    offset: usize,
    limit: usize,
    what: &str,
) {
    let want: Vec<&(String, String)> = full.iter().skip(offset).take(limit).collect();
    assert_eq!(
        got.len(),
        want.len(),
        "{what}: the window's length\n{got:?}\n{want:?}"
    );
    let key_of: BTreeMap<&str, &str> = full.iter().map(|(k, r)| (r.as_str(), k.as_str())).collect();
    let gk: Vec<&str> = got
        .iter()
        .map(|r| {
            *key_of
                .get(r.as_str())
                .unwrap_or_else(|| panic!("{what}: {r} is not in the input"))
        })
        .collect();
    let wk: Vec<&str> = want.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(gk, wk, "{what}: the keys by position\n{got:?}");
    let (first, last) = (wk.first().copied(), wk.last().copied());
    let rows = |v: &mut dyn Iterator<Item = String>| {
        let mut x: Vec<String> = v.collect();
        x.sort();
        x
    };
    for k in wk
        .iter()
        .copied()
        .collect::<std::collections::BTreeSet<_>>()
    {
        let g = rows(&mut got.iter().filter(|r| key_of[r.as_str()] == k).cloned());
        let all = rows(
            &mut full
                .iter()
                .filter(|(fk, _)| fk == k)
                .map(|(_, r)| r.clone()),
        );
        if Some(k) != first && Some(k) != last {
            assert_eq!(g, all, "{what}: the rows of key {k}");
        } else {
            let mut pool = all.clone();
            for r in &g {
                let i = pool
                    .iter()
                    .position(|x| x == r)
                    .unwrap_or_else(|| panic!("{what}: {r} more often than the input holds it"));
                pool.remove(i);
            }
        }
    }
}

/// The whole ordered result of a query from the model, as (key, row) pairs.
type Full = fn(&BTreeMap<u32, i64>) -> Vec<(String, String)>;

/// A query, its slice, and its whole ordered result from the model of subject values.
struct Case {
    q: &'static str,
    offset: usize,
    limit: usize,
    full: Full,
}

fn key(v: i64) -> String {
    format!("{v:+012}")
}

fn by_value_asc(m: &BTreeMap<u32, i64>) -> Vec<(String, String)> {
    let mut v: Vec<(i64, u32)> = m.iter().map(|(s, v)| (*v, *s)).collect();
    v.sort();
    v.into_iter()
        .map(|(v, s)| (key(v), format!("s{s} {v}")))
        .collect()
}

fn by_value_desc_subject(m: &BTreeMap<u32, i64>) -> Vec<(String, String)> {
    let mut v: Vec<(i64, String)> = m.iter().map(|(s, v)| (*v, format!("s{s}"))).collect();
    v.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    // the subject breaks the value's ties, so every row has its own key
    v.into_iter()
        .map(|(v, s)| (format!("{} {s}", key(-v)), format!("{s} {v}")))
        .collect()
}

fn subjects_by_value(m: &BTreeMap<u32, i64>) -> Vec<(String, String)> {
    let mut v: Vec<(i64, u32)> = m.iter().map(|(s, v)| (*v, *s)).collect();
    v.sort();
    v.into_iter()
        .map(|(v, s)| (key(v), format!("s{s}")))
        .collect()
}

fn values(m: &BTreeMap<u32, i64>) -> Vec<(String, String)> {
    let mut v: Vec<i64> = m.values().copied().collect();
    v.sort();
    v.into_iter().map(|v| (key(v), v.to_string())).collect()
}

fn distinct_values_desc(m: &BTreeMap<u32, i64>) -> Vec<(String, String)> {
    let mut v: Vec<i64> = m.values().copied().collect();
    v.sort();
    v.dedup();
    v.reverse();
    v.into_iter().map(|v| (key(-v), v.to_string())).collect()
}

fn counts_desc(m: &BTreeMap<u32, i64>) -> Vec<(String, String)> {
    let mut n: BTreeMap<i64, i64> = BTreeMap::new();
    for v in m.values() {
        *n.entry(*v).or_default() += 1;
    }
    let mut v: Vec<(i64, i64)> = n.into_iter().collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    v.into_iter()
        .map(|(v, n)| (format!("{} {}", key(-n), key(v)), format!("{v} {n}")))
        .collect()
}

fn negated(m: &BTreeMap<u32, i64>) -> Vec<(String, String)> {
    let mut v: Vec<(i64, String)> = m.iter().map(|(s, v)| (-*v, format!("s{s}"))).collect();
    v.sort();
    v.into_iter()
        .map(|(k, s)| (format!("{} {s}", key(k)), format!("{s} {}", -k)))
        .collect()
}

/// Each value once, at the place of its first subject.
fn values_by_first_subject(m: &BTreeMap<u32, i64>) -> Vec<(String, String)> {
    let mut first: BTreeMap<i64, String> = BTreeMap::new();
    for (s, v) in m {
        let s = format!("s{s}");
        let at = first.entry(*v).or_insert_with(|| s.clone());
        if s < *at {
            *at = s;
        }
    }
    let mut v: Vec<(String, String)> = first.into_iter().map(|(v, s)| (s, v.to_string())).collect();
    v.sort();
    v
}

/// Each value once, at the place of its last subject, last first.
fn values_by_last_subject_desc(m: &BTreeMap<u32, i64>) -> Vec<(String, String)> {
    let mut last: BTreeMap<i64, String> = BTreeMap::new();
    for (s, v) in m {
        let at = last.entry(*v).or_default();
        *at = format!("s{s}").max(at.clone());
    }
    let mut v: Vec<(String, String)> = last.into_iter().map(|(v, s)| (s, v.to_string())).collect();
    v.sort_by(|a, b| b.cmp(a));
    v
}

const CASES: &[Case] = &[
    Case {
        q: "SELECT ?s ?v WHERE { ?s :v ?v } ORDER BY ?v",
        offset: 0,
        limit: usize::MAX,
        full: by_value_asc,
    },
    Case {
        q: "SELECT ?s ?v WHERE { ?s :v ?v } ORDER BY DESC(?v) ?s OFFSET 4",
        offset: 4,
        limit: usize::MAX,
        full: by_value_desc_subject,
    },
    Case {
        q: "SELECT ?v WHERE { ?s :v ?v } ORDER BY ?v",
        offset: 0,
        limit: usize::MAX,
        full: values,
    },
    Case {
        q: "SELECT DISTINCT ?v WHERE { ?s :v ?v } ORDER BY ?s",
        offset: 0,
        limit: usize::MAX,
        full: values_by_first_subject,
    },
    Case {
        q: "SELECT DISTINCT ?v WHERE { ?s :v ?v } ORDER BY ?s LIMIT 3 OFFSET 1",
        offset: 1,
        limit: 3,
        full: values_by_first_subject,
    },
    Case {
        q: "SELECT DISTINCT ?v WHERE { ?s :v ?v } ORDER BY DESC(?s) LIMIT 2",
        offset: 0,
        limit: 2,
        full: values_by_last_subject_desc,
    },
    Case {
        q: "SELECT ?s ?v WHERE { ?s :v ?v } ORDER BY ?v LIMIT 6 OFFSET 20",
        offset: 20,
        limit: 6,
        full: by_value_asc,
    },
    Case {
        q: "SELECT ?s ?v WHERE { ?s :v ?v } ORDER BY ?v LIMIT 5",
        offset: 0,
        limit: 5,
        full: by_value_asc,
    },
    Case {
        q: "SELECT ?s ?v WHERE { ?s :v ?v } ORDER BY DESC(?v) ?s LIMIT 3 OFFSET 4",
        offset: 4,
        limit: 3,
        full: by_value_desc_subject,
    },
    Case {
        q: "SELECT ?s WHERE { ?s :v ?v } ORDER BY ?v LIMIT 4 OFFSET 2",
        offset: 2,
        limit: 4,
        full: subjects_by_value,
    },
    Case {
        q: "SELECT ?v WHERE { ?s :v ?v } ORDER BY ?v LIMIT 6",
        offset: 0,
        limit: 6,
        full: values,
    },
    Case {
        q: "SELECT DISTINCT ?v WHERE { ?s :v ?v } ORDER BY DESC(?v) LIMIT 3 OFFSET 1",
        offset: 1,
        limit: 3,
        full: distinct_values_desc,
    },
    Case {
        q: "SELECT ?v (COUNT(?s) AS ?n) WHERE { ?s :v ?v } GROUP BY ?v ORDER BY DESC(?n) ?v LIMIT 3",
        offset: 0,
        limit: 3,
        full: counts_desc,
    },
    Case {
        q: "SELECT ?s ?v WHERE { ?s :v ?v } ORDER BY (0 - ?v) ?s LIMIT 2 OFFSET 1",
        offset: 1,
        limit: 2,
        full: negated,
    },
    Case {
        q: "SELECT ?s ?v WHERE { ?s :v ?v } ORDER BY ?v LIMIT 0",
        offset: 0,
        limit: 0,
        full: by_value_asc,
    },
];

fn triple(s: u32, v: i64) -> String {
    format!(":s{s} :v \"{v}\"^^<{INT}>")
}

/// Random histories of single-valued subjects: each commit adds, removes or changes a
/// few, and some remove many at once, which runs the reserves out.
fn differential(seed: u64, subjects: u32, range: i64, steps: usize, remaps: bool) {
    let mut rng = StdRng::seed_from_u64(seed);
    let s = Store::in_memory(StoreOptions::default());
    let mut model: BTreeMap<u32, i64> = BTreeMap::new();
    let mut init = String::new();
    for i in 0..subjects {
        if rng.random_bool(0.7) {
            let v = rng.random_range(0..range);
            model.insert(i, v);
            init.push_str(&triple(i, v));
            init.push_str(" . ");
        }
    }
    upd(&s, &format!("INSERT DATA {{ {init} }}"));
    let mut cs: Vec<Circuit> = CASES.iter().map(|c| circuit(&s, c.q)).collect();
    let mut clients: Vec<Vec<String>> = cs.iter().map(window).collect();
    for (k, c) in CASES.iter().enumerate() {
        check_window(&clients[k], &(c.full)(&model), c.offset, c.limit, c.q);
    }
    for n in 0..steps {
        let (mut del, mut ins) = (String::new(), String::new());
        let many = rng.random_bool(0.05);
        let changes = if many {
            subjects as usize / 2
        } else {
            rng.random_range(1..4)
        };
        let mut touched = std::collections::BTreeSet::new();
        for _ in 0..changes {
            let i = rng.random_range(0..subjects);
            // one change per subject and commit, so that the model follows the update
            if !touched.insert(i) {
                continue;
            }
            if let Some(v) = model.remove(&i) {
                del.push_str(&triple(i, v));
                del.push_str(" . ");
                if !many && rng.random_bool(0.5) {
                    let v = rng.random_range(0..range);
                    model.insert(i, v);
                    ins.push_str(&triple(i, v));
                    ins.push_str(" . ");
                }
            } else if !many {
                let v = rng.random_range(0..range);
                model.insert(i, v);
                ins.push_str(&triple(i, v));
                ins.push_str(" . ");
            }
        }
        upd(
            &s,
            &format!("DELETE DATA {{ {del} }} ; INSERT DATA {{ {ins} }}"),
        );
        let remap = remaps && n % 17 == 16;
        for (k, c) in CASES.iter().enumerate() {
            let circ = &mut cs[k];
            if remap {
                // a checkpoint's encoding round trip keeps the rows and their order
                let snap = circ.snap.clone().expect("built");
                let before = window(circ);
                let body = circ.encode(&snap).expect("encode");
                circ.decode(&body, &snap).expect("decode");
                assert_eq!(window(circ), before, "{}: the window after a load", c.q);
            }
            step(&s, circ);
            apply_moves(&mut clients[k], circ);
            let got = window(circ);
            assert_eq!(clients[k], got, "{} step {n}: the client's copy", c.q);
            check_window(
                &got,
                &(c.full)(&model),
                c.offset,
                c.limit,
                &format!("{} step {n} seed {seed}", c.q),
            );
        }
    }
}

#[test]
fn windows_follow_the_model_through_random_histories() {
    for seed in 0..6 {
        differential(seed, 40, 12, 120, true);
    }
}

#[test]
fn windows_follow_the_model_without_reloads() {
    for seed in 0..6 {
        differential(seed, 40, 12, 120, false);
    }
}

#[test]
fn windows_refill_their_reserves_on_large_inputs() {
    for seed in 100..102 {
        differential(seed, 400, 300, 80, true);
    }
}

fn window_op(c: &Circuit) -> &super::ops::window::Window {
    c.root.result_window().expect("a window").0
}

/// Inserts and deletes above, inside and below the window, with an offset.
#[test]
fn changes_around_the_window_move_its_rows() {
    let s = Store::in_memory(StoreOptions::default());
    let data: Vec<String> = (1..=10).map(|i| triple(i, i as i64)).collect();
    upd(&s, &format!("INSERT DATA {{ {} }}", data.join(" . ")));
    let q = "SELECT ?s WHERE { ?s :v ?v } ORDER BY ?v LIMIT 3 OFFSET 2";
    let mut c = circuit(&s, q);
    assert_eq!(window(&c), ["s3", "s4", "s5"]);
    let moves = |c: &Circuit| {
        let (r, a) = c.moves().expect("the pass reached the window");
        let f = |v: Vec<(u64, Vec<Option<Term>>, u64)>| {
            v.into_iter()
                .map(|(p, t, n)| format!("{p}:{}x{n}", canon(&t[0])))
                .collect::<Vec<_>>()
        };
        (f(r), f(a))
    };
    // before the offset: every row moves down one place
    upd(&s, &format!("INSERT DATA {{ {} }}", triple(0, 0)));
    step(&s, &mut c);
    assert_eq!(window(&c), ["s2", "s3", "s4"]);
    assert_eq!(moves(&c), (vec!["2:s5x1".into()], vec!["0:s2x1".into()]));
    // a delete before the offset moves them back up
    upd(&s, &format!("DELETE DATA {{ {} }}", triple(0, 0)));
    step(&s, &mut c);
    assert_eq!(window(&c), ["s3", "s4", "s5"]);
    assert_eq!(moves(&c), (vec!["0:s2x1".into()], vec!["2:s5x1".into()]));
    // after the window: nothing to send
    upd(&s, &format!("INSERT DATA {{ {} }}", triple(20, 100)));
    step(&s, &mut c);
    assert_eq!(moves(&c), (vec![], vec![]));
    // inside the window
    upd(&s, &format!("DELETE DATA {{ {} }}", triple(4, 4)));
    step(&s, &mut c);
    assert_eq!(window(&c), ["s3", "s5", "s6"]);
    assert_eq!(moves(&c), (vec!["1:s4x1".into()], vec!["2:s6x1".into()]));
    // a row that moves inside the window keeps its terms and changes its position
    upd(
        &s,
        &format!(
            "DELETE DATA {{ {} }} ; INSERT DATA {{ {} }}",
            triple(6, 6),
            triple(6, 4)
        ),
    );
    step(&s, &mut c);
    assert_eq!(window(&c), ["s3", "s6", "s5"]);
    assert_eq!(moves(&c), (vec!["2:s6x1".into()], vec!["1:s6x1".into()]));
    assert!(c.result.iter().count() == 3);
}

/// Duplicates count once per copy, and a window may cut through a row's copies.
#[test]
fn duplicates_take_one_position_each() {
    let s = Store::in_memory(StoreOptions::default());
    let data: Vec<String> = (1..=6)
        .map(|i| triple(i, if i <= 3 { 1 } else { 2 }))
        .collect();
    upd(&s, &format!("INSERT DATA {{ {} }}", data.join(" . ")));
    let mut c = circuit(
        &s,
        "SELECT ?v WHERE { ?s :v ?v } ORDER BY ?v LIMIT 4 OFFSET 1",
    );
    assert_eq!(window(&c), ["1", "1", "2", "2"]);
    let mut client = window(&c);
    upd(&s, &format!("DELETE DATA {{ {} }}", triple(1, 1)));
    step(&s, &mut c);
    apply_moves(&mut client, &c);
    assert_eq!(window(&c), ["1", "2", "2", "2"]);
    assert_eq!(client, window(&c));
}

/// A run of deletions at the front empties the reserve once per `max(k, 100)` rows.
#[test]
fn the_reserve_refills_once_per_hundred_deletions() {
    let s = Store::in_memory(StoreOptions::default());
    let data: Vec<String> = (0..300).map(|i| triple(i, i as i64)).collect();
    upd(&s, &format!("INSERT DATA {{ {} }}", data.join(" . ")));
    let q = "SELECT ?s WHERE { ?s :v ?v } ORDER BY ?v LIMIT 2";
    let mut c = circuit(&s, q);
    for i in 0..250u32 {
        upd(&s, &format!("DELETE DATA {{ {} }}", triple(i, i as i64)));
        step(&s, &mut c);
        assert_eq!(window(&c), [format!("s{}", i + 1), format!("s{}", i + 2)]);
    }
    // the operator keeps 2 + 100 rows, so 250 deletions empty it twice
    assert_eq!(window_op(&c).refills, 2);
}

/// The compiler's choices: windows where the order is maintained, recompute nodes
/// elsewhere, and no positions for a window in a subquery.
#[test]
fn windows_and_their_fallbacks_compile() {
    let parse = |q: &str| sparql::parse_query(&format!("{PREFIX}{q}"), None, &[]).unwrap();
    let c = |q: &str| compile(&parse(q), None).unwrap();
    for q in [
        "SELECT ?s WHERE { ?s :v ?v } ORDER BY ?v LIMIT 3",
        "SELECT ?s WHERE { ?s :v ?v } ORDER BY (?v * 2) LIMIT 3 OFFSET 2",
        "SELECT DISTINCT ?v WHERE { ?s :v ?v } ORDER BY ?v LIMIT 3",
        "SELECT ?s WHERE { GRAPH :g { ?s :v ?v } } ORDER BY ?v LIMIT 3",
        "SELECT ?s WHERE { ?s :v ?v } ORDER BY ?v",
        "SELECT ?s WHERE { ?s :v ?v } ORDER BY ?v OFFSET 3",
        // the order of DISTINCT rows by a variable they do not hold
        "SELECT DISTINCT ?s WHERE { ?s :v ?v } ORDER BY ?v LIMIT 3",
        "SELECT DISTINCT ?s WHERE { ?s :v ?v } ORDER BY ?v",
    ] {
        let k = c(q);
        assert!(!k.root.has_recompute(), "{q}: {:#?}", k.root.plan(&k.vars));
        assert!(
            k.root.result_window().is_some_and(|(w, _)| w.positions),
            "{q}"
        );
    }
    for q in [
        "SELECT ?s WHERE { ?s :v ?v } ORDER BY DESC(EXISTS { ?s :q ?y }) LIMIT 1",
        "SELECT ?g ?s WHERE { GRAPH ?g { { SELECT ?s WHERE { ?s :v ?v } ORDER BY ?v LIMIT 3 } } }",
    ] {
        assert!(c(q).root.has_recompute(), "{q}");
    }
    // LIMIT without ORDER BY chooses rows and gives them no positions
    let k = c("SELECT ?s WHERE { ?s :v ?v } LIMIT 3");
    assert!(!k.root.has_recompute());
    assert!(
        k.root
            .result_window()
            .is_some_and(|(w, _)| w.by_terms && !w.positions)
    );
    let k =
        c("SELECT ?s ?x WHERE { { SELECT ?s WHERE { ?s :v ?v } ORDER BY ?v LIMIT 3 } ?s :w ?x }");
    assert!(!k.root.has_recompute());
    assert!(k.root.result_window().is_none());
    fn has_window(n: &super::ops::Node) -> bool {
        matches!(n.op, Op::Window(_)) || n.children().iter().any(|c| has_window(c))
    }
    assert!(has_window(&k.root));
}

/// A window in a subquery strips its key columns and follows the engine.
#[test]
fn a_window_in_a_subquery_follows_the_engine() {
    let s = Store::in_memory(StoreOptions::default());
    let data: Vec<String> = (1..=8)
        .map(|i| format!("{} . :s{i} :w :x{}", triple(i, i as i64 * 3 % 7), i % 3))
        .collect();
    upd(&s, &format!("INSERT DATA {{ {} }}", data.join(" . ")));
    let q = "SELECT ?s ?x WHERE { { SELECT ?s WHERE { ?s :v ?v } ORDER BY ?v ?s LIMIT 3 OFFSET 1 } ?s :w ?x }";
    let mut c = circuit(&s, q);
    let oracle = |s: &Store| {
        let r = sparql::query(
            s.snapshot(),
            &format!("{PREFIX}{q}"),
            &QueryOptions {
                no_cache: true,
                ..Default::default()
            },
        )
        .unwrap();
        let mut v: Vec<String> = r
            .test_application_rows()
            .iter()
            .map(|r| r.iter().map(canon).collect::<Vec<_>>().join(" "))
            .collect();
        v.sort();
        v
    };
    let got = |c: &Circuit| {
        let mut v: Vec<String> = c
            .rows()
            .into_iter()
            .flat_map(|(r, w)| {
                std::iter::repeat_n(
                    r.iter().map(canon).collect::<Vec<_>>().join(" "),
                    w as usize,
                )
            })
            .collect();
        v.sort();
        v
    };
    assert_eq!(got(&c), oracle(&s));
    for u in [
        format!("DELETE DATA {{ {} }}", triple(1, 3)),
        format!("INSERT DATA {{ {} }}", triple(9, 0)),
        "INSERT DATA { :s9 :w :x1 }".to_string(),
    ] {
        upd(&s, &u);
        step(&s, &mut c);
        assert!(c.moves().is_none());
        assert_eq!(got(&c), oracle(&s), "{u}");
    }
}

/// Review of item 419: a refill that finds more copies of a kept row adds them to its
/// entry, so later deletions remove every copy.
#[test]
fn a_refill_adds_copies_to_the_kept_entry() {
    let s = Store::in_memory(StoreOptions::default());
    let data: Vec<String> = (0..200).map(|i| triple(i, 1)).collect();
    upd(&s, &format!("INSERT DATA {{ {} }}", data.join(" . ")));
    let mut c = circuit(&s, "SELECT ?v WHERE { ?s :v ?v } ORDER BY ?v LIMIT 10");
    let del = |from: u32, to: u32| {
        let d: Vec<String> = (from..to).map(|i| triple(i, 1)).collect();
        format!("DELETE DATA {{ {} }}", d.join(" . "))
    };
    upd(&s, &del(0, 105));
    step(&s, &mut c);
    assert_eq!(window(&c).len(), 10);
    assert_eq!(window_op(&c).refills, 1);
    upd(&s, &del(105, 195));
    step(&s, &mut c);
    assert_eq!(window(&c), ["1"; 5]);
    upd(&s, &del(195, 200));
    step(&s, &mut c);
    assert!(window(&c).is_empty());
}

/// Review of item 419: a refill evaluates its input again, whose `SAMPLE` may then take
/// another value than the maintained one, and the window keeps only rows the input holds.
#[test]
fn a_refill_follows_rows_its_input_changed() {
    let s = Store::in_memory(StoreOptions::default());
    let data: Vec<String> = (0..200)
        .map(|i| format!(":g{i:03} :w \"10\"^^<{INT}>"))
        .collect();
    upd(&s, &format!("INSERT DATA {{ {} }}", data.join(" . ")));
    let q = "SELECT ?g (SAMPLE(?x) AS ?s) WHERE { ?g :w ?x } GROUP BY ?g ORDER BY ?g LIMIT 2";
    let mut c = circuit(&s, q);
    assert_eq!(window(&c), ["g000 10", "g001 10"]);
    upd(&s, &format!("INSERT DATA {{ :g000 :w \"1\"^^<{INT}> }}"));
    step(&s, &mut c);
    let d: Vec<String> = (1..=101)
        .map(|i| format!(":g{i:03} :w \"10\"^^<{INT}>"))
        .collect();
    upd(&s, &format!("DELETE DATA {{ {} }}", d.join(" . ")));
    step(&s, &mut c);
    assert_eq!(window_op(&c).refills, 1);
    let w = window(&c);
    assert_eq!(w.len(), 2);
    assert!(w[0].starts_with("g000 ") && w[1] == "g102 10", "{w:?}");
}

/// Review of item 419: a large insert into a window that held its whole input keeps the
/// window's vector, and its charge, near the cap.
#[test]
fn a_large_insert_keeps_the_window_bounded() {
    let s = Store::in_memory(StoreOptions::default());
    let mut c = circuit(&s, "SELECT ?s WHERE { ?s :v ?v } ORDER BY ?v LIMIT 1");
    let data: Vec<String> = (0..5000).map(|i| triple(i, i as i64)).collect();
    upd(&s, &format!("INSERT DATA {{ {} }}", data.join(" . ")));
    step(&s, &mut c);
    assert_eq!(window(&c), ["s0"]);
    let w = window_op(&c);
    assert!(w.slots() <= 2 * 101 + 64, "{} slots", w.slots());
    assert!(c.root.bytes() < 200_000, "{} bytes", c.root.bytes());
}

/// Review of item 419: the hidden key of an order expression cannot take the name of a
/// query's variable.
#[test]
fn a_hidden_key_never_meets_a_query_variable() {
    let s = Store::in_memory(StoreOptions::default());
    let q = "SELECT ?__incr1 WHERE { VALUES ?__incr1 { 1 2 } } ORDER BY (0 - ?__incr1) LIMIT 1";
    let c = circuit(&s, q);
    assert_eq!(window(&c), ["2"]);
}

/// Review of item 419: a refill gives a kept row the key that the maintained input has,
/// whatever a new evaluation of the input would sample.
#[test]
fn a_refill_keeps_the_sample_its_input_maintains() {
    let s = Store::in_memory(StoreOptions::default());
    let mut data = vec![format!(":g0 :w \"300\"^^<{INT}>")];
    data.extend((1..=102).map(|i| format!(":g{i} :w \"{}\"^^<{INT}>", 100 + i)));
    upd(&s, &format!("INSERT DATA {{ {} }}", data.join(" . ")));
    let q = "SELECT ?g ?x WHERE { { SELECT ?g (SAMPLE(?v) AS ?x) WHERE { ?g :w ?v } GROUP BY ?g } } ORDER BY DESC(?x) LIMIT 2";
    let mut c = circuit(&s, q);
    assert_eq!(window(&c), ["g0 300", "g102 202"]);
    // the maintained sample of g0 stays 300, and a refill reads the maintained groups
    upd(&s, &format!("INSERT DATA {{ :g0 :w \"1\"^^<{INT}> }}"));
    step(&s, &mut c);
    assert_eq!(window(&c), ["g0 300", "g102 202"]);
    let d: Vec<String> = (2..=102)
        .map(|i| format!(":g{i} :w \"{}\"^^<{INT}>", 100 + i))
        .collect();
    upd(&s, &format!("DELETE DATA {{ {} }}", d.join(" . ")));
    step(&s, &mut c);
    assert_eq!(window_op(&c).refills, 1);
    assert_eq!(window(&c), ["g0 300", "g1 101"]);
}

/// Review of item 419: a LIMIT or OFFSET beyond the 64-bit signed range neither wraps
/// nor loses rows.
#[test]
fn huge_limits_and_offsets_do_not_wrap() {
    let s = Store::in_memory(StoreOptions::default());
    let data: Vec<String> = (1..=10).map(|i| triple(i, i as i64)).collect();
    upd(&s, &format!("INSERT DATA {{ {} }}", data.join(" . ")));
    let all = circuit(
        &s,
        "SELECT ?s WHERE { ?s :v ?v } ORDER BY ?v LIMIT 10000000000000000000",
    );
    assert_eq!(window(&all).len(), 10);
    let none = circuit(
        &s,
        "SELECT ?s WHERE { ?s :v ?v } ORDER BY ?v LIMIT 10 OFFSET 18446744073709551615",
    );
    assert!(window(&none).is_empty());
}

/// A window under a provenance setting refills like one without, and each of its rows
/// has the witnesses of its input row.
#[test]
fn a_window_with_provenance_refills() {
    use super::prov::Provenance;
    let s = Store::in_memory(StoreOptions::default());
    let data: Vec<String> = (0..150).map(|i| triple(i, i as i64)).collect();
    upd(&s, &format!("INSERT DATA {{ {} }}", data.join(" . ")));
    let q = "SELECT ?s WHERE { ?s :v ?v } ORDER BY ?v LIMIT 2";
    let parsed = sparql::parse_query(&format!("{PREFIX}{q}"), None, &[]).expect("parse");
    let mut c = Circuit::new(compile(&parsed, None).expect("compile"), None);
    c.set_provenance(Provenance::why()).expect("provenance");
    c.build(s.snapshot(), &Control::none()).expect("build");
    assert_eq!(window(&c), ["s0", "s1"]);
    let d: Vec<String> = (0..120).map(|i| triple(i, i as i64)).collect();
    upd(&s, &format!("DELETE DATA {{ {} }}", d.join(" . ")));
    step(&s, &mut c);
    assert_eq!(window(&c), ["s120", "s121"]);
    assert_eq!(window_op(&c).refills, 1);
    for (r, w) in c.result.iter() {
        let a = c.annotation(r).expect("an annotation");
        assert_eq!(a.count, w);
        assert!(!a.truncated, "a window's derivations are known");
        assert_eq!(a.witnesses.len(), 1);
    }
}

/// Composite lists have no total order, so a window that holds them rebuilds its rows at
/// each pass, keeps the right number of rows and takes them from the input.
#[test]
fn a_window_over_keys_without_a_total_order_rebuilds() {
    const LIST: &str = "http://w3id.org/awslabs/neptune/SPARQL-CDTs/List";
    let s = Store::in_memory(StoreOptions::default());
    let date = |i: u32, two: bool| {
        let rest = if two { ", null" } else { "" };
        format!(":d{i} :v \"[{i}{rest}]\"^^<{LIST}>")
    };
    let data: Vec<String> = (0..20).map(|i| date(i, i % 2 == 0)).collect();
    upd(&s, &format!("INSERT DATA {{ {} }}", data.join(" . ")));
    let q = "SELECT ?s WHERE { ?s :v ?v } ORDER BY ?v LIMIT 3 OFFSET 1";
    let mut c = circuit(&s, q);
    let names: std::collections::BTreeSet<String> = (0..20).map(|i| format!("d{i}")).collect();
    let check = |c: &Circuit, left: &std::collections::BTreeSet<String>| {
        let w = window(c);
        assert_eq!(w.len(), 3.min(left.len().saturating_sub(1)));
        let mut seen = std::collections::BTreeSet::new();
        for r in &w {
            assert!(left.contains(r), "{r} is not in the input");
            assert!(seen.insert(r.clone()), "{r} twice");
        }
    };
    check(&c, &names);
    assert!(window_op(&c).partial(), "the keys have no total order");
    let mut left = names;
    for i in 0..18u32 {
        upd(&s, &format!("DELETE DATA {{ {} }}", date(i, i % 2 == 0)));
        left.remove(&format!("d{i}"));
        step(&s, &mut c);
        check(&c, &left);
    }
    upd(&s, &format!("INSERT DATA {{ {} }}", date(30, false)));
    left.insert("d30".into());
    step(&s, &mut c);
    check(&c, &left);
}

/// The published rows of a version in order, one string per copy.
fn published_rows(v: &sparkles_core::sparql::viewsvc::ViewVersion) -> Vec<String> {
    let mut out = Vec::new();
    for (r, n) in v.to_view_rows().rows {
        let s = r.iter().map(canon).collect::<Vec<_>>().join(" ");
        for _ in 0..n {
            out.push(s.clone());
        }
    }
    out
}

/// An ordered pass that leaves every row of the window at its place publishes the
/// previous table under the new commit. A pass whose rows change places with the same
/// bag, one under another term interpretation and one that changes the window build a
/// new table, and a reader pinned to an older version keeps reading its rows.
#[test]
fn an_unmoved_window_publishes_its_previous_table() {
    let s = Store::in_memory(StoreOptions::default());
    let data: Vec<String> = (1..=10).map(|i| triple(i, i as i64)).collect();
    upd(&s, &format!("INSERT DATA {{ {} }}", data.join(" . ")));
    let q = "SELECT ?s WHERE { ?s :v ?v FILTER(?v < 50) } ORDER BY ?v LIMIT 3";
    let mut c = circuit(&s, q);
    let version = |c: &Circuit| c.version.clone().expect("a published version");
    let still = |c: &Circuit| {
        let (r, a) = c.moves().expect("the pass reached the window");
        r.is_empty() && a.is_empty()
    };
    let pinned = version(&c);
    assert_eq!(published_rows(&pinned), ["s1", "s2", "s3"]);

    // a row the filter drops: the window's input does not change
    upd(&s, &format!("INSERT DATA {{ {} }}", triple(20, 100)));
    step(&s, &mut c);
    let v = version(&c);
    assert!(still(&c));
    assert_eq!(v.commit, s.snapshot().commit);
    assert!(
        std::sync::Arc::ptr_eq(&v.table, &pinned.table),
        "an unmoved window's table"
    );

    // a row in the reserve after the window: the input changes and the window does not
    upd(&s, &format!("INSERT DATA {{ {} }}", triple(21, 30)));
    step(&s, &mut c);
    let v = version(&c);
    assert!(still(&c));
    assert_eq!(v.commit, s.snapshot().commit);
    assert!(
        std::sync::Arc::ptr_eq(&v.table, &pinned.table),
        "a reserve change's table"
    );
    assert_eq!(published_rows(&v), ["s1", "s2", "s3"]);

    // s1 moves after s2: the projected bag stays and the positions change
    upd(
        &s,
        &format!(
            "DELETE DATA {{ {} }} ; INSERT DATA {{ {} }}",
            triple(1, 1),
            triple(1, 2)
        ),
    );
    step(&s, &mut c);
    assert!(!still(&c));
    let v = version(&c);
    assert!(
        !std::sync::Arc::ptr_eq(&v.table, &pinned.table),
        "a moved window's table"
    );
    assert_eq!(window(&c), ["s2", "s1", "s3"]);
    assert_eq!(published_rows(&v), ["s2", "s1", "s3"]);
    assert_eq!(
        published_rows(&pinned),
        ["s1", "s2", "s3"],
        "a pinned reader"
    );

    // a row enters the window
    let pinned = v;
    upd(&s, &format!("INSERT DATA {{ {} }}", triple(0, 0)));
    step(&s, &mut c);
    let v = version(&c);
    assert!(
        !std::sync::Arc::ptr_eq(&v.table, &pinned.table),
        "a changed window's table"
    );
    assert_eq!(published_rows(&v), ["s0", "s2", "s1"]);
    assert_eq!(
        published_rows(&pinned),
        ["s2", "s1", "s3"],
        "a pinned reader"
    );

    // another term interpretation: a compaction switches the generation, and a row the
    // filter drops makes the pass that remaps the ids
    let pinned = v;
    let before = s.snapshot().generation.uid;
    s.compact().expect("compact");
    upd(&s, &format!("INSERT DATA {{ {} }}", triple(22, 200)));
    assert_ne!(s.snapshot().generation.uid, before, "a new generation");
    let d = DeltaSet::read(&s, c.applied, &Control::none());
    c.advance(&d, &Control::none()).expect("advance");
    let v = version(&c);
    assert!(
        !std::sync::Arc::ptr_eq(&v.table, &pinned.table),
        "a table under remapped ids"
    );
    assert_eq!(v.commit, s.snapshot().commit);
    assert_eq!(published_rows(&v), ["s0", "s2", "s1"]);
    assert_eq!(
        published_rows(&pinned),
        ["s0", "s2", "s1"],
        "a pinned reader"
    );
}

#[test]
fn refill_keeps_partial_copies_across_offset_and_later_deletions() {
    let s = Store::in_memory(StoreOptions::default());
    let batch = |from: u32, to: u32| {
        (from..to)
            .map(|i| triple(i, if i < 350 { 1 } else { 2 }))
            .collect::<Vec<_>>()
            .join(" . ")
    };
    upd(&s, &format!("INSERT DATA {{ {} }}", batch(0, 400)));
    let mut c = circuit(
        &s,
        "SELECT ?v WHERE { ?s :v ?v } ORDER BY ?v LIMIT 10 OFFSET 5",
    );
    upd(&s, &format!("DELETE DATA {{ {} }}", batch(0, 104)));
    step(&s, &mut c);
    assert_eq!(window_op(&c).refills, 1);
    assert_eq!(window(&c), ["1"; 10]);
    upd(&s, &format!("DELETE DATA {{ {} }}", batch(104, 341)));
    step(&s, &mut c);
    assert_eq!(
        window(&c),
        ["1", "1", "1", "1", "2", "2", "2", "2", "2", "2"]
    );
}

/// `LIMIT` without `ORDER BY` reports the first rows in the order of their terms'
/// N-Triples forms after any history, and gives them no positions.
#[test]
fn a_limit_without_an_order_follows_the_data_alone() {
    let mut rng = StdRng::seed_from_u64(7);
    let s = Store::in_memory(StoreOptions::default());
    let mut model: BTreeMap<u32, i64> = BTreeMap::new();
    let cases = [(5usize, 0usize), (3, 4), (0, 0), (200, 1)];
    let mut cs: Vec<Circuit> = cases
        .iter()
        .map(|(k, m)| {
            circuit(
                &s,
                &format!("SELECT ?s ?v WHERE {{ ?s :v ?v }} LIMIT {k} OFFSET {m}"),
            )
        })
        .collect();
    for n in 0..150 {
        let i = rng.random_range(0..160u32);
        let del = model.remove(&i).map(|v| triple(i, v)).unwrap_or_default();
        let mut ins = String::new();
        if n < 40 || rng.random_bool(0.5) {
            for j in 0..if n < 10 { 20 } else { 1 } {
                let i = (i + j) % 160;
                if let std::collections::btree_map::Entry::Vacant(e) = model.entry(i) {
                    let v = e.insert(rng.random_range(0..9));
                    ins.push_str(&triple(i, *v));
                    ins.push_str(" . ");
                }
            }
        }
        upd(
            &s,
            &format!("DELETE DATA {{ {del} }} ; INSERT DATA {{ {ins} }}"),
        );
        let mut all: Vec<(String, String)> = model
            .iter()
            .map(|(s, v)| (format!("<http://ex/s{s}>"), format!("s{s} {v}")))
            .collect();
        all.sort();
        for ((k, m), c) in cases.iter().zip(&mut cs) {
            step(&s, c);
            assert!(c.ordered_rows().is_none() && c.moves().is_none());
            let mut got: Vec<String> = c
                .rows()
                .into_iter()
                .map(|(r, w)| {
                    assert_eq!(w, 1);
                    r.iter().map(canon).collect::<Vec<_>>().join(" ")
                })
                .collect();
            got.sort();
            let mut want: Vec<String> = all
                .iter()
                .skip(*m)
                .take(*k)
                .map(|(_, r)| r.clone())
                .collect();
            want.sort();
            assert_eq!(got, want, "LIMIT {k} OFFSET {m} step {n}");
        }
    }
}

/// The annotations of a window's rows are those of a build from the same data, through
/// refills, copies beyond the window's edges and changes of a derivation that leave the
/// row's copies.
#[test]
fn a_windows_annotations_follow_its_input() {
    use super::prov::Provenance;
    let queries = [
        "SELECT ?s ?v WHERE { ?s :v ?v . ?s :tag ?t } ORDER BY ?v ?s LIMIT 6 OFFSET 3",
        "SELECT ?s ?v WHERE { ?s :v ?v . ?s :tag ?t } ORDER BY DESC(?v) ?s",
        "SELECT ?s ?v WHERE { ?s :v ?v . ?s :tag ?t } LIMIT 5",
        "SELECT DISTINCT ?v WHERE { ?s :v ?v . ?s :tag ?t } ORDER BY ?s ?v LIMIT 3",
    ];
    let make = |s: &Store, q: &str, mode: Provenance| {
        let parsed = sparql::parse_query(&format!("{PREFIX}{q}"), None, &[]).expect("parse");
        let mut c = Circuit::new(compile(&parsed, None).expect("compile"), None);
        c.set_provenance(mode).expect("provenance");
        c.build(s.snapshot(), &Control::none()).expect("build");
        c
    };
    let annotated = |c: &Circuit| {
        let mut out: Vec<_> = c
            .result
            .iter()
            .map(|(r, w)| {
                let terms = c.decode_rows(&[(r.clone(), w)]).remove(0).0;
                let a = c.annotation(r).expect("an annotation");
                (
                    terms.iter().map(canon).collect::<Vec<_>>().join(" "),
                    w,
                    a.count,
                    a.truncated,
                    a.witnesses,
                )
            })
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    };
    for mode in [
        Provenance::Count,
        Provenance::Lineage,
        Provenance::Why { max_witnesses: 64 },
    ] {
        let mut rng = StdRng::seed_from_u64(11);
        let s = Store::in_memory(StoreOptions::default());
        let tag = |i: u32, t: u32| format!(":s{i} :tag :t{t}");
        let mut held: std::collections::BTreeSet<String> = Default::default();
        for i in 0..150u32 {
            held.insert(triple(i, (i % 30) as i64));
            for t in 0..1 + i % 3 {
                held.insert(tag(i, t));
            }
        }
        let all: Vec<String> = held.iter().cloned().collect();
        upd(&s, &format!("INSERT DATA {{ {} }}", all.join(" . ")));
        let mut cs: Vec<Circuit> = queries.iter().map(|q| make(&s, q, mode)).collect();
        for n in 0..60 {
            let (mut del, mut ins) = (Vec::new(), Vec::new());
            if n % 15 == 14 {
                // the front of every window, so that the reserves run out
                del.extend(held.iter().filter(|t| t.contains(" :v ")).take(70).cloned());
            } else {
                for _ in 0..3 {
                    let i = rng.random_range(0..150u32);
                    let t = if rng.random_bool(0.5) {
                        tag(i, rng.random_range(0..3))
                    } else {
                        triple(i, rng.random_range(0..30))
                    };
                    if del.contains(&t) || ins.contains(&t) {
                        continue;
                    }
                    if held.contains(&t) {
                        del.push(t);
                    } else {
                        ins.push(t);
                    }
                }
            }
            for t in &del {
                held.remove(t);
            }
            held.extend(ins.iter().cloned());
            upd(
                &s,
                &format!(
                    "DELETE DATA {{ {} }} ; INSERT DATA {{ {} }}",
                    del.join(" . "),
                    ins.join(" . ")
                ),
            );
            for (q, c) in queries.iter().zip(&mut cs) {
                if n % 13 == 12 {
                    let snap = c.snap.clone().expect("built");
                    let body = c.encode(&snap).expect("encode");
                    c.decode(&body, &snap).expect("decode");
                }
                step(&s, c);
                let fresh = make(&s, q, mode);
                assert_eq!(annotated(c), annotated(&fresh), "{q} {mode:?} step {n}");
            }
        }
    }
}

/// A pass over a window with a large offset reads the rows near its edges and the
/// changed rows, and the offset's rows stay unread.
#[test]
fn a_large_offset_reads_the_windows_edges() {
    let s = Store::in_memory(StoreOptions::default());
    let data: Vec<String> = (0..20_000).map(|i| triple(i, i as i64)).collect();
    upd(&s, &format!("INSERT DATA {{ {} }}", data.join(" . ")));
    let mut c = circuit(
        &s,
        "SELECT ?s WHERE { ?s :v ?v } ORDER BY ?v LIMIT 10 OFFSET 15000",
    );
    let mut client = window(&c);
    assert_eq!(client[0], "s15000");
    let steps = std::rc::Rc::new(std::cell::Cell::new(0u64));
    let seen = steps.clone();
    super::ops::window::OUTPUT_SCAN_STEP.with(|h| {
        *h.borrow_mut() = Some(Box::new(move || seen.set(seen.get() + 1)));
    });
    for (i, u) in [
        format!("DELETE DATA {{ {} }}", triple(3, 3)),
        format!("INSERT DATA {{ {} }}", triple(30_000, 40)),
        format!("DELETE DATA {{ {} }}", triple(15_004, 15_004)),
        format!("INSERT DATA {{ {} }}", triple(30_001, 19_999)),
    ]
    .iter()
    .enumerate()
    {
        upd(&s, u);
        step(&s, &mut c);
        apply_moves(&mut client, &c);
        assert_eq!(client, window(&c), "update {i}");
    }
    super::ops::window::OUTPUT_SCAN_STEP.with(|h| *h.borrow_mut() = None);
    assert!(steps.get() < 400, "{} entries read", steps.get());
}

/// A whole-query re-evaluation of an ordered query keeps the answer's order and reports
/// the moves between two answers.
#[test]
fn a_reevaluated_order_reports_its_moves() {
    let s = Store::in_memory(StoreOptions::default());
    let data: Vec<String> = (0..30).map(|i| triple(i, (i as i64 * 7) % 11)).collect();
    upd(&s, &format!("INSERT DATA {{ {} }}", data.join(" . ")));
    let q =
        "SELECT ?s ?v WHERE { ?s :v ?v } ORDER BY DESC(EXISTS { ?s :q ?y }) ?v ?s LIMIT 8 OFFSET 1";
    let mut c = circuit(&s, q);
    assert!(c.root.has_recompute());
    let mut client = window(&c);
    assert_eq!(client.len(), 8);
    for i in 0..40u32 {
        upd(
            &s,
            &match i % 4 {
                0 => format!("INSERT DATA {{ :s{} :q 1 }}", i % 30),
                1 => format!("DELETE DATA {{ {} }}", triple(i, (i as i64 * 7) % 11)),
                2 => format!("INSERT DATA {{ {} }}", triple(100 + i, 2)),
                _ => format!("DELETE DATA {{ :s{} :q 1 }}", (i - 3) % 30),
            },
        );
        if i == 20 {
            let snap = c.snap.clone().expect("built");
            let body = c.encode(&snap).expect("encode");
            c.decode(&body, &snap).expect("decode");
        }
        step(&s, &mut c);
        apply_moves(&mut client, &c);
        assert_eq!(client, window(&c), "update {i}");
        let r = sparql::query(
            s.snapshot(),
            &format!("{PREFIX}{q}"),
            &QueryOptions {
                no_cache: true,
                ..Default::default()
            },
        )
        .unwrap();
        let want: Vec<String> = r
            .test_application_rows()
            .iter()
            .map(|r| r.iter().map(canon).collect::<Vec<_>>().join(" "))
            .collect();
        assert_eq!(client, want, "update {i}");
    }
}

/// An evaluation from scratch reports the moves from the rows before it, with local
/// terms, across a generation switch and for a whole-query re-evaluation alike.
#[test]
fn an_evaluation_from_scratch_reports_its_moves() {
    for q in [
        "SELECT ?s ?v WHERE { ?s :v ?v } ORDER BY ?v ?s LIMIT 8 OFFSET 1",
        "SELECT (CONCAT(\"made \", STR(?v)) AS ?t) WHERE { ?s :v ?v } ORDER BY ?v",
        "SELECT ?s WHERE { ?s :v ?v } ORDER BY DESC(EXISTS { ?s :q ?y }) ?v ?s LIMIT 9",
    ] {
        let s = Store::in_memory(StoreOptions::default());
        let data: Vec<String> = (0..30).map(|i| triple(i, (i as i64 * 7) % 11)).collect();
        upd(&s, &format!("INSERT DATA {{ {} }}", data.join(" . ")));
        let mut c = circuit(&s, q);
        let mut client = window(&c);
        for i in 0..12u32 {
            upd(
                &s,
                &format!(
                    "DELETE DATA {{ {} }} ; INSERT DATA {{ {} . {} }}",
                    triple(i, (i as i64 * 7) % 11),
                    triple(50 + i, i as i64),
                    triple(i, 20 - i as i64)
                ),
            );
            if i == 6 {
                s.compact().expect("compact");
            }
            let order = c.order_id();
            if i % 3 == 2 {
                // a pass between two evaluations
                step(&s, &mut c);
            } else {
                let mut d = DeltaSet::read(&s, c.applied, &Control::none());
                d.complete = false;
                let a = c.advance(&d, &Control::none()).expect("advance");
                assert!(matches!(a, Advance::Reset(_)));
            }
            assert_eq!(c.order_id(), order, "{q}: the order keeps its name");
            apply_moves(&mut client, &c);
            assert_eq!(client, window(&c), "{q} step {i}");
        }
        c.build(s.snapshot(), &Control::none()).expect("build");
        assert!(c.moves().is_none(), "a build has no rows before it");
    }
}

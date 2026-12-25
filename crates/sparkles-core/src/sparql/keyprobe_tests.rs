//! Join estimates from probing the values of a small input: VALUES tables and small
//! patterns joined with larger ones are estimated from counts of the actual values, and
//! answers never change.

use super::*;
use crate::io::{RdfFormat, Source};
use crate::store::{Store, StoreOptions};

const PREFIXES: &str = "PREFIX ex: <http://ex.org/> ";

fn off() -> Optimizations {
    Optimizations {
        probed_keys: false,
        ..Optimizations::ALL
    }
}

fn opts(opt: Optimizations) -> QueryOptions {
    QueryOptions {
        optimizations: Some(opt),
        no_cache: true,
        ..Default::default()
    }
}

fn load(ttl: String) -> Store {
    let s = Store::in_memory(StoreOptions::default());
    s.load(&[Source::from_bytes(
        ttl.into_bytes(),
        RdfFormat::Turtle,
        None,
    )])
    .unwrap();
    s
}

/// `n` subjects with a name and an age; every fourth has three tags, and every tenth is
/// of class `ex:C`.
fn people(n: usize) -> String {
    let mut t = String::from("@prefix ex: <http://ex.org/> .\n");
    for i in 0..n {
        t.push_str(&format!("ex:s{i} ex:name \"n{i}\" ; ex:age {} .\n", i % 70));
        if i % 4 == 0 {
            t.push_str(&format!("ex:s{i} ex:tag ex:t1, ex:t2, ex:t3 .\n"));
        }
        if i % 10 == 0 {
            t.push_str(&format!("ex:s{i} a ex:C .\n"));
        }
    }
    t
}

fn root_est(snap: &Arc<crate::store::Snapshot>, q: &str, opt: Optimizations) -> f64 {
    let (_, info) = explain(snap.clone(), &format!("{PREFIXES}{q}"), &opts(opt))
        .unwrap_or_else(|e| panic!("{q}: {e}"));
    // below the projection
    let mut p = &info;
    while p.operator == "Project" {
        p = &p.children[0];
    }
    p.estimated_rows
}

fn answer(snap: &Arc<crate::store::Snapshot>, q: &str, opt: Optimizations) -> Vec<String> {
    let r = query(snap.clone(), &format!("{PREFIXES}{q}"), &opts(opt))
        .unwrap_or_else(|e| panic!("{q}: {e}"));
    let mut rows: Vec<String> = r
        .test_application_rows()
        .into_iter()
        .map(|row| {
            row.into_iter()
                .map(|t| t.map_or("UNDEF".to_string(), |t| t.to_string()))
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect();
    rows.sort();
    rows
}

/// VALUES of subjects that all have the pattern: the estimate is the number of rows,
/// where the estimate from distinct values takes off 30%.
#[test]
fn values_joined_with_patterns_are_estimated_from_their_keys() {
    let s = load(people(4000));
    let snap = s.snapshot();
    let keys: Vec<String> = (0..400).map(|i| format!("ex:s{}", i * 8)).collect();
    let values = format!("VALUES ?s {{ {} }}", keys.join(" "));
    for (q, rows) in [
        (
            format!("SELECT * WHERE {{ {values} ?s ex:name ?n }}"),
            400.0,
        ),
        // every eighth subject has the tags
        (
            format!("SELECT * WHERE {{ {values} ?s ex:tag ?t }}"),
            1200.0,
        ),
        (
            format!("SELECT * WHERE {{ {values} ?s ex:name ?n ; ex:age ?a }}"),
            400.0,
        ),
    ] {
        assert_eq!(
            answer(&snap, &q, Optimizations::ALL).len() as f64,
            rows,
            "{q}"
        );
        let est = root_est(&snap, &q, Optimizations::ALL);
        assert!(
            (est - rows).abs() <= rows * 0.05,
            "{q}: estimated {est} for {rows}"
        );
        let old = root_est(&snap, &q, off());
        assert!(old < rows * 0.75, "{q}: {old} without probes");
    }
}

/// A small pattern drives the join: `?s a ex:C` holds every tenth subject, of which
/// those divisible by 20 have tags.
#[test]
fn small_patterns_are_estimated_from_their_keys() {
    let s = load(people(4000));
    let snap = s.snapshot();
    let q = "SELECT * WHERE { ?s a ex:C ; ex:tag ?t }";
    assert_eq!(answer(&snap, q, Optimizations::ALL).len(), 600);
    let est = root_est(&snap, q, Optimizations::ALL);
    assert!((est - 600.0).abs() <= 120.0, "estimated {est} for 600");
}

/// Random joins of VALUES and small patterns with larger ones: the same solutions with
/// the estimates on and off (a debug build also checks that the join ordering's
/// summaries match the plans built from them).
#[test]
fn probed_estimates_never_change_answers() {
    let s = load(people(600));
    let snap = s.snapshot();
    let mut x = 0x2545_f491_4f6c_dd1du64;
    let mut next = move || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    let pats = [
        "?s ex:name ?n",
        "?s ex:age ?a",
        "?s ex:tag ?t",
        "?s a ex:C",
        "?s ex:age 7",
        "?s ex:tag ex:t2",
    ];
    for round in 0..50 {
        let mut q = String::from("SELECT * WHERE { ");
        if round % 2 == 0 {
            let k = 1 + next() % 40;
            let keys: Vec<String> = (0..k).map(|_| format!("ex:s{}", next() % 700)).collect();
            q.push_str(&format!("VALUES ?s {{ {} }} ", keys.join(" ")));
        }
        let n = 1 + next() as usize % 4;
        for _ in 0..n {
            q.push_str(pats[next() as usize % pats.len()]);
            q.push_str(" . ");
        }
        if round % 5 == 0 {
            q.push_str("?t ex:x ?y . ");
        }
        q.push('}');
        assert_eq!(
            answer(&snap, &q, Optimizations::ALL),
            answer(&snap, &q, off()),
            "{q}"
        );
    }
}

/// A sample that finds no value of a pattern, among values it did not all probe, says
/// only that few match: the join is estimated with the rule of succession and the
/// pattern's rows per value. Probing every value keeps an exact empty join.
#[test]
fn a_sample_without_hits_is_not_an_empty_join() {
    use super::keyprobe::{Measure, est};
    let sampled = Measure {
        m: 0.0,
        f: 0.0,
        rows: 300.0,
        d: 10.0,
        keys: 32,
        complete: false,
    };
    // 1,000 rows, 1/34 of them matching 30 rows each
    let e = est(1000.0, 300.0, &sampled);
    assert!((e - 1000.0 / 34.0 * 30.0).abs() < 1e-6, "{e}");
    let complete = Measure {
        complete: true,
        ..sampled
    };
    assert_eq!(est(1000.0, 300.0, &complete), 1.0);
    // a hit keeps the measured mean
    let hit = Measure {
        m: 2.0,
        f: 0.5,
        ..sampled
    };
    assert_eq!(est(1000.0, 300.0, &hit), 2000.0);
}

/// A small class whose few members a pattern points at: LUBM's `?u a University . ?d
/// subOrganizationOf ?u`, where only ten of a thousand universities have departments.
#[test]
fn few_matching_values_of_a_small_input_are_not_estimated_at_one_row() {
    let mut t = String::from("@prefix ex: <http://ex.org/> .\n");
    for i in 0..1000 {
        t.push_str(&format!("ex:u{i} a ex:U .\n"));
    }
    for d in 0..300 {
        t.push_str(&format!("ex:d{d} ex:sub ex:u{} .\n", d % 10 * 97));
    }
    let s = load(t);
    let snap = s.snapshot();
    let q = "SELECT * WHERE { ?u a ex:U . ?d ex:sub ?u }";
    // the node sets aside, so that the probes estimate the join
    let probes = Optimizations {
        node_sets: false,
        ..Optimizations::ALL
    };
    assert_eq!(answer(&snap, q, probes).len(), 300);
    // the first query reads the blocks that later ones probe
    let _ = answer(&snap, q, probes);
    let est = root_est(&snap, q, probes);
    assert!(est >= 30.0, "estimated {est} for 300");
    let with_sets = root_est(&snap, q, Optimizations::ALL);
    assert!(
        (with_sets - 300.0).abs() <= 1.0,
        "estimated {with_sets} for 300 from the node sets"
    );
}

/// Probed keys cover a small input only when its values were read whole: a scan that
/// stopped at its row limit gave the values of its first rows, and a value after them was
/// never probed.
#[test]
fn keys_cover_a_source_only_when_it_was_read_whole() {
    use super::keyprobe::covers_every_value;
    let ids = |v: &[u64]| v.iter().map(|&x| crate::id::Id(x)).collect::<Vec<_>>();
    let vals = ids(&[1, 1, 2, 3, 3]);
    assert!(covers_every_value(&vals, &ids(&[1, 2, 3]), true));
    assert!(!covers_every_value(&vals, &ids(&[1, 3]), true));
    assert!(!covers_every_value(&vals, &ids(&[1, 2, 3]), false));
}

#[test]
fn large_sources_and_projected_subplans_use_bounded_key_samples() {
    let mut data = String::from("@prefix ex: <http://ex.org/> .\n");
    for i in 0..2400 {
        data.push_str(&format!("ex:s{i} ex:b {i} ; ex:c 1,2 .\n"));
        if i < 1200 {
            data.push_str(&format!("ex:s{i} ex:a {i} .\n"));
        }
    }
    let s = load(data);
    let snap = s.snapshot();
    let probe = Optimizations {
        characteristic_sets: false,
        ..Optimizations::ALL
    };
    for q in [
        "SELECT * WHERE { ?s ex:a ?x ; ex:c ?y }",
        "SELECT * WHERE { { SELECT ?s WHERE { ?s ex:a ?x } } ?s ex:c ?y }",
        "SELECT * WHERE { { SELECT ?s WHERE { ?s ex:a ?x ; ex:b ?z } } ?s ex:c ?y }",
    ] {
        let est = root_est(&snap, q, probe);
        assert_eq!(est, root_est(&snap, q, probe));
        let rows = answer(&snap, q, probe);
        assert_eq!(rows.len(), 2400);
        assert_eq!(rows, answer(&snap, q, off()));
        assert_eq!(est, root_est(&snap, q, probe));
        assert!((est - 2400.0).abs() < 1.0, "{q}: {est}");
    }
}

#[test]
fn fixed_subject_conditions_each_spoke_on_the_previous_hits() {
    let mut data = String::from("@prefix ex: <http://ex.org/> .\n");
    for i in 0..200 {
        if i < 16 {
            data.push_str(&format!("ex:shop ex:offers ex:s{i} .\n"));
        }
        if i % 2 == 0 {
            data.push_str(&format!("ex:s{i} ex:tag 1,2 ; ex:name {i} .\n"));
        }
    }
    let s = load(data);
    let snap = s.snapshot();
    let q = "SELECT * WHERE { ex:shop ex:offers ?s . ?s ex:name ?n ; ex:tag ?t }";
    let rows = answer(&snap, q, Optimizations::ALL);
    assert_eq!(rows.len(), 16);
    assert_eq!(rows, answer(&snap, q, off()));
    let est = root_est(&snap, q, Optimizations::ALL);
    assert!((est - 16.0).abs() < 0.01, "estimated {est}");
}

#[test]
fn unrelated_pending_write_keeps_default_graph_probes() {
    let store = Store::in_memory(StoreOptions::default());
    store
        .load_base(&[Source::from_bytes(
            people(100).into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let q = "SELECT * WHERE { VALUES ?s { ex:s0 ex:s4 ex:s8 ex:s12 } ?s ex:tag ?t }";
    assert_eq!(root_est(&store.snapshot(), q, Optimizations::ALL), 12.0);
    crate::sparql::update::update(
        &store,
        "INSERT DATA { <urn:s> <urn:p> 0 }",
        &QueryOptions::default(),
    )
    .unwrap();
    let snap = store.snapshot();
    assert!(!snap.delta.is_empty());
    assert_eq!(root_est(&snap, q, Optimizations::ALL), 12.0);
    crate::sparql::update::update(&store, &format!("{PREFIXES} DELETE DATA {{ ex:s0 ex:tag ex:t1 }} ; INSERT DATA {{ GRAPH ex:g {{ ex:s4 ex:tag ex:x }} ex:s8 ex:tag ex:x, ex:y }}"), &QueryOptions::default()).unwrap();
    let snap = store.snapshot();
    assert_eq!(root_est(&snap, q, Optimizations::ALL), 13.0);
    assert_eq!(answer(&snap, q, off()).len(), 13);
}

#[test]
fn probe_plans_survive_cold_warm_and_evicted_blocks() {
    use crate::index::{BLOCK_ROWS, Perm};
    use std::fmt::Write;
    let store = Store::in_memory(StoreOptions::default());
    let mut ttl = String::new();
    for i in 0..9 * BLOCK_ROWS {
        writeln!(ttl, "<urn:s> <urn:p> {i} .").unwrap();
    }
    store
        .load_base(&[Source::from_bytes(
            ttl.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let snap = store.snapshot();
    let index = snap.perm(Perm::Pos);
    assert_eq!(index.blocks.len(), 9);
    let plan = |values: &str| {
        let q = format!("SELECT * WHERE {{ VALUES ?o {{ {values} }} ?s <urn:p> ?o }}");
        let (_, info) = explain(snap.clone(), &q, &opts(Optimizations::ALL)).unwrap();
        (serde_json::to_value(&info).unwrap(), info.estimated_rows)
    };
    let three = format!("1 {} {}", BLOCK_ROWS + 1, 2 * BLOCK_ROWS + 1);
    let wide = (0..9)
        .map(|i| (i * BLOCK_ROWS + 1).to_string())
        .collect::<Vec<_>>()
        .join(" ");
    let cold = plan(&three);
    let declined = plan(&wide);
    assert_eq!(cold.1, 3.0);
    assert_ne!(declined.1, 9.0);
    assert_eq!(cold, plan(&three));
    assert_eq!(declined, plan(&wide));
    for b in 0..index.blocks.len() {
        snap.cache.get_cols(index, b, 0b1111).unwrap();
    }
    assert_eq!(cold, plan(&three));
    assert_eq!(declined, plan(&wide));
    for b in 0..index.blocks.len() {
        for c in 0..4 {
            snap.cache.evict_column(index, b, c);
        }
    }
    assert_eq!(cold, plan(&three));
    assert_eq!(declined, plan(&wide));
    // A scan of an entire predicate omits the constant predicate column.
    for b in 0..index.blocks.len() {
        snap.cache.get_cols(index, b, 0b1110).unwrap();
        if snap.cache.has_cols(index, b, 1) {
            snap.cache.evict_column(index, b, 0);
        }
    }
    let two = format!(
        "{} {} {} {}",
        BLOCK_ROWS + 1,
        BLOCK_ROWS + 2,
        2 * BLOCK_ROWS + 1,
        2 * BLOCK_ROWS + 2
    );
    assert_eq!(plan(&two).1, 4.0);
    // The blocks' predicate is constant, so the probe holds no column of it for a block.
    assert!(
        snap.cache.held_parts(&[index])[0]
            .iter()
            .all(|&(_, _, mask)| mask & 1 == 0)
    );
}

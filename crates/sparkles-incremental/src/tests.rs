//! Differential tests: after every commit, a circuit's result equals the query
//! evaluated at the commit's snapshot (spec F13 §11).

use super::circuit::{Advance, Circuit, DeltaSet};
use super::compile::{Kind, compile};
use super::r#gen::{self as generator, QueryGen, Step};
use oxrdf::Term;
use rand::rngs::StdRng;
use rand::{RngExt, SeedableRng};
use sparkles_core::access::GraphAccess;
use sparkles_core::io::RdfFormat;
use sparkles_core::sparql::{self, QueryOptions};
use sparkles_core::store::{Store, StoreOptions};
use sparkles_core::task::Control;
use std::sync::Arc;

const PREFIX: &str = "PREFIX : <http://ex/> PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#> ";

fn canon(t: &Option<Term>) -> String {
    match t {
        None => "UNDEF".into(),
        Some(Term::BlankNode(_)) => "_:b".into(),
        Some(t) => t.to_string(),
    }
}

/// The query's result at the store's head as sorted rows of the circuit's columns.
fn oracle(store: &Store, q: &str, cols: &[String], kind: Kind) -> Vec<String> {
    oracle_as(store, q, cols, kind, None)
}

/// [`oracle`] for a reader with `access`, over its masked snapshot.
fn oracle_as(
    store: &Store,
    q: &str,
    cols: &[String],
    kind: Kind,
    access: Option<&Arc<GraphAccess>>,
) -> Vec<String> {
    let r = sparql::query(
        store.snapshot(),
        &format!("{PREFIX}{q}"),
        &QueryOptions {
            graphs: access.cloned(),
            no_cache: true,
            ..Default::default()
        },
    )
    .expect("oracle query");
    let mut out: Vec<String> = match kind {
        Kind::Ask => {
            if r.boolean {
                vec!["true".into()]
            } else {
                vec![]
            }
        }
        Kind::Construct => r
            .triples()
            .iter()
            .map(|t| {
                let s = canon(&Some(Term::from(t.subject.clone())));
                let o = canon(&Some(t.object.clone()));
                format!("{s} {} {o}", t.predicate)
            })
            .collect(),
        Kind::Select => {
            let idx: Vec<usize> = cols
                .iter()
                .map(|c| r.variables().iter().position(|v| v == c).expect("column"))
                .collect();
            r.test_application_rows()
                .iter()
                .map(|row| {
                    idx.iter()
                        .map(|&i| canon(&row[i]))
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .collect()
        }
    };
    out.sort();
    out
}

fn result(c: &Circuit) -> Vec<String> {
    let mut out = Vec::new();
    if c.kind == Kind::Ask {
        if c.result.total() > 0 {
            out.push("true".into());
        }
        return out;
    }
    for (row, w) in c.rows() {
        assert!(w > 0, "a negative weight in the result");
        let s = row.iter().map(canon).collect::<Vec<_>>().join(" ");
        for _ in 0..w {
            out.push(s.clone());
        }
    }
    out.sort();
    out
}

fn circuit(store: &Store, q: &str) -> Circuit {
    let parsed = sparql::parse_query(&format!("{PREFIX}{q}"), None, &[]).expect("parse");
    let mut c = Circuit::new(compile(&parsed, None).expect("compile"), None);
    c.build(store.snapshot(), &Control::none()).expect("build");
    c
}

fn step(store: &Store, c: &mut Circuit) -> Advance {
    let d = DeltaSet::read(store, c.applied, &Control::none());
    assert!(d.complete, "the changes of a transaction are known");
    let a = c.advance(&d, &Control::none()).expect("advance");
    assert!(!matches!(a, Advance::Reset(_)), "a pass reset");
    a
}

fn check(store: &Store, c: &Circuit, q: &str, what: &str) {
    let want = oracle(store, q, &c.columns(), c.kind);
    let got = result(c);
    assert_eq!(got, want, "{what}: {q}\nplan: {:#?}", c.plan());
}

const DATA: &str = r#"
@prefix : <http://ex/> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
:a :memberOf :t1 . :b :memberOf :t1 . :c :memberOf :t2 .
:a :age 30 . :b :age 40 . :c :age 50 .
:a :knows :b . :b :knows :c .
"#;

fn upd(s: &Store, u: &str) -> sparkles_core::Result<sparkles_core::sparql::update::UpdateStats> {
    sparkles_core::sparql::update::update(s, u, &QueryOptions::default())
}

fn store() -> Store {
    let s = Store::in_memory(StoreOptions::default());
    s.load(&[sparkles_core::io::Source::from_bytes(
        DATA.as_bytes().to_vec(),
        RdfFormat::Turtle,
        None,
    )])
    .expect("load");
    s
}

const QUERIES: &[&str] = &[
    "SELECT ?team (COUNT(?p) AS ?n) WHERE { ?p :memberOf ?team } GROUP BY ?team",
    "SELECT * WHERE { ?a :knows ?b . ?b :knows ?c }",
    "SELECT * WHERE { ?p :memberOf ?t OPTIONAL { ?t rdfs:label ?l } }",
    "SELECT * WHERE { ?p :memberOf ?t MINUS { ?p :left true } }",
    "SELECT * WHERE { ?p :memberOf ?t FILTER NOT EXISTS { ?p :left true } }",
    "SELECT * WHERE { ?p :memberOf ?t FILTER EXISTS { ?p :age ?x } }",
    "SELECT ?x WHERE { { ?x :memberOf :t1 } UNION { ?x :knows ?y } }",
    "SELECT ?p ?y WHERE { ?p :age ?a FILTER(?a > 35) BIND(?a + 1 AS ?y) }",
    "SELECT DISTINCT ?t WHERE { ?p :memberOf ?t }",
    "SELECT ?p ?t WHERE { VALUES ?t { :t1 :t3 } ?p :memberOf ?t }",
    "SELECT ?t (SUM(?a) AS ?s) (AVG(?a) AS ?m) (COUNT(DISTINCT ?a) AS ?d) WHERE { ?p :memberOf ?t . ?p :age ?a } GROUP BY ?t",
    "SELECT (COUNT(*) AS ?n) WHERE { ?p :memberOf ?t }",
    "SELECT ?g ?s WHERE { GRAPH ?g { ?s :memberOf ?t } }",
    "SELECT ?s ?o WHERE { ?s :knows/:memberOf ?o }",
    "SELECT ?s ?o WHERE { ?s :knows|:memberOf ?o }",
    "SELECT ?s ?o WHERE { ?s :knows+ ?o }",
    "SELECT ?t ?n ?l WHERE { { SELECT ?t (COUNT(*) AS ?n) WHERE { ?p :memberOf ?t } GROUP BY ?t } OPTIONAL { ?t rdfs:label ?l } }",
    "SELECT * WHERE { ?p :memberOf ?t OPTIONAL { ?t rdfs:label ?l } ?p :age ?a }",
    "SELECT ?t ?n WHERE { ?p :memberOf ?t } ORDER BY ?t LIMIT 1",
    "ASK { ?p :left true }",
    "CONSTRUCT { ?p :inTeam ?t . ?t :hasMember [ :who ?p ] } WHERE { ?p :memberOf ?t }",
    "SELECT * WHERE { ?p :memberOf ?t OPTIONAL { ?p :age ?a FILTER(?a > 35) } }",
    "SELECT ?t (COUNT(?l) AS ?n) WHERE { ?p :memberOf ?t OPTIONAL { ?p rdfs:label ?l } } GROUP BY ?t HAVING (COUNT(?l) > 0)",
    "SELECT * WHERE { GRAPH :g1 { ?s ?p ?o } }",
    "SELECT ?s (CONCAT(STR(?s), \"-x\") AS ?k) WHERE { ?s :memberOf ?t }",
    // the aggregates of spec F13 §4.2 (item 418)
    "SELECT ?t (MIN(?a) AS ?lo) (MAX(?a) AS ?hi) WHERE { ?p :memberOf ?t . ?p :age ?a } GROUP BY ?t",
    "SELECT (MIN(?a) AS ?lo) (MAX(?s) AS ?hi) (MIN(DISTINCT ?o) AS ?m) WHERE { ?s :age ?a . ?s ?q ?o }",
    "SELECT ?t (MIN(?l) AS ?lo) (MAX(?a) AS ?hi) WHERE { ?p :memberOf ?t OPTIONAL { ?p rdfs:label ?l } OPTIONAL { ?p :age ?a } } GROUP BY ?t",
    "SELECT ?t (MIN(?a) AS ?lo) (COUNT(*) AS ?n) WHERE { ?p :memberOf ?t . ?p :age ?a } GROUP BY ?t HAVING (MIN(?a) > 30 && COUNT(*) < 3)",
    "SELECT ?t (MAX(?a + 1) AS ?hi) WHERE { ?p :memberOf ?t . ?p :age ?a } GROUP BY ?t",
    // correlated EXISTS: an outer variable in a filter of the pattern, a shared variable
    // the outer rows do not always bind, an EXISTS inside an expression, and an empty
    // path at an outer variable
    "SELECT ?p ?a WHERE { ?p :age ?a FILTER EXISTS { ?q :age ?b FILTER(?b > ?a) } }",
    "SELECT * WHERE { ?p :memberOf ?t OPTIONAL { ?p :age ?a } FILTER NOT EXISTS { ?x :age ?a . ?x :knows ?p } }",
    "SELECT ?p WHERE { ?p :memberOf ?t FILTER(?t = :t2 || EXISTS { ?p :knows ?x FILTER(?x != ?t) }) }",
    "SELECT ?p ?t WHERE { ?p :memberOf ?t FILTER EXISTS { ?p :knows* :c } }",
    "SELECT ?p ?a WHERE { ?p :age ?a FILTER NOT EXISTS { ?p :knows ?q . ?q :age ?b FILTER(?b < ?a) } FILTER EXISTS { ?p :memberOf ?t } }",
];

const UPDATES: &[&str] = &[
    "INSERT DATA { :d :memberOf :t2 }",
    "INSERT DATA { :x rdfs:label \"X\" }",
    "INSERT DATA { :t1 rdfs:label \"One\" }",
    "DELETE DATA { :a :memberOf :t1 } ; INSERT DATA { :a :memberOf :t1 }",
    "INSERT DATA { :b :left true }",
    "DELETE DATA { :b :memberOf :t1 }",
    "INSERT DATA { :c :knows :a . :d :age 60 }",
    "INSERT DATA { GRAPH :g1 { :e :memberOf :t1 } }",
    "DELETE DATA { :b :left true }",
    "INSERT DATA { :a rdfs:label \"A\" . :d :age 25.5 }",
    "DELETE DATA { :t1 rdfs:label \"One\" }",
    "DELETE DATA { GRAPH :g1 { :e :memberOf :t1 } }",
    "INSERT DATA { :b :memberOf :t1 . :b :knows :d }",
    "DELETE WHERE { ?s :age ?a }",
];

#[test]
fn circuits_follow_the_oracle_through_a_history() {
    for q in QUERIES {
        let s = store();
        let mut c = circuit(&s, q);
        check(&s, &c, q, "after the build");
        for u in UPDATES {
            upd(&s, &format!("{PREFIX}{u}")).expect("update");
            step(&s, &mut c);
            check(&s, &c, q, u);
        }
    }
}

#[test]
fn several_commits_apply_as_one_pass() {
    for q in QUERIES {
        let s = store();
        let mut c = circuit(&s, q);
        for u in UPDATES.chunks(3) {
            for x in u {
                upd(&s, &format!("{PREFIX}{x}")).expect("update");
            }
            step(&s, &mut c);
            check(&s, &c, q, "a run of commits");
        }
    }
}

#[test]
fn a_commit_outside_the_footprint_runs_no_pass() {
    let s = store();
    let q = QUERIES[0];
    let mut c = circuit(&s, q);
    upd(
        &s,
        &format!("{PREFIX}INSERT DATA {{ :x <http://xmlns.com/foaf/0.1/name> \"X\" }}"),
    )
    .expect("update");
    assert!(matches!(step(&s, &mut c), Advance::Skipped));
    upd(&s, &format!("{PREFIX}INSERT DATA {{ :d :memberOf :t2 }}")).expect("update");
    match step(&s, &mut c) {
        Advance::Changed(d) => assert_eq!(d.len(), 2, "removed (t2, 1) and added (t2, 2)"),
        _ => panic!("expected a change"),
    }
    // no net change, no diff
    upd(
        &s,
        &format!("{PREFIX}DELETE DATA {{ :a :memberOf :t1 }} ; INSERT DATA {{ :a :memberOf :t1 }}"),
    )
    .expect("update");
    match step(&s, &mut c) {
        Advance::Skipped => {}
        Advance::Changed(d) => assert!(d.is_empty()),
        Advance::Reset(_) => panic!("no reset expected"),
    }
}

#[test]
fn plans_mark_their_modes() {
    let parse = |q: &str| sparql::parse_query(&format!("{PREFIX}{q}"), None, &[]).unwrap();
    let recomputed: Vec<&str> = QUERIES
        .iter()
        .filter(|q| compile(&parse(q), None).unwrap().root.has_recompute())
        .copied()
        .collect();
    // ORDER BY with LIMIT is an ordered window (item 419)
    assert_eq!(recomputed, Vec::<&str>::new());
}

#[test]
fn refused_and_recomputed_features() {
    let parse = |q: &str| sparql::parse_query(&format!("{PREFIX}{q}"), None, &[]).unwrap();
    let e = compile(
        &parse("SELECT ?x WHERE { ?x :p ?y FILTER(?y < NOW()) }"),
        None,
    )
    .unwrap_err();
    assert!(e.to_string().contains("NOW"), "{e}");
    let c = compile(&parse("SELECT ?p ?q WHERE { ?p :knows+ ?q }"), None).unwrap();
    assert!(!c.root.has_recompute() && c.root.has_fixpoint());
    let c = compile(&parse("SELECT ?p ?q WHERE { ?p :knows? ?q }"), None).unwrap();
    assert!(c.root.has_recompute());
    let c = compile(
        &parse("SELECT ?p ?q WHERE { ?p (:knows/:knows*)+ ?q }"),
        None,
    )
    .unwrap();
    assert!(c.root.has_recompute());
    let c = compile(&parse(QUERIES[0]), None).unwrap();
    assert!(!c.root.has_recompute());
}

#[test]
fn a_state_survives_encoding_and_a_generation_switch() {
    let s = store();
    for q in QUERIES {
        let mut c = circuit(&s, q);
        let body = c.encode(&s.snapshot()).unwrap();
        let mut c2 = circuit(&s, q);
        c2.decode(&body, &s.snapshot()).unwrap();
        assert_eq!(result(&c), result(&c2), "{q}");
        upd(
            &s,
            &format!("{PREFIX}INSERT DATA {{ :z :memberOf :t9 . :z :age 7 }}"),
        )
        .unwrap();
        s.compact().unwrap();
        step(&s, &mut c);
        check(&s, &c, q, "after a compaction");
        upd(
            &s,
            &format!("{PREFIX}DELETE DATA {{ :z :memberOf :t9 . :z :age 7 }}"),
        )
        .unwrap();
        step(&s, &mut c);
        check(&s, &c, q, "after a compaction and a delete");
    }
}

#[test]
fn random_histories_follow_the_oracle() {
    let subjects = [":a", ":b", ":c", ":d", ":e"];
    let preds = [":memberOf", ":knows", ":age", "rdfs:label", ":left"];
    let objects = [":t1", ":t2", ":a", ":b", "1", "2", "\"x\"", "true"];
    let graphs = ["", "GRAPH :g1", "GRAPH :g2"];
    for seed in 0..6u64 {
        let mut rng = StdRng::seed_from_u64(seed);
        for q in QUERIES {
            let s = store();
            let mut c = circuit(&s, q);
            for _ in 0..12 {
                let mut ops = Vec::new();
                for _ in 0..rng.random_range(1..4) {
                    let t = format!(
                        "{} {} {}",
                        subjects[rng.random_range(0..subjects.len())],
                        preds[rng.random_range(0..preds.len())],
                        objects[rng.random_range(0..objects.len())]
                    );
                    let g = graphs[rng.random_range(0..graphs.len())];
                    let body = if g.is_empty() {
                        t
                    } else {
                        format!("{g} {{ {t} }}")
                    };
                    let verb = if rng.random_bool(0.6) {
                        "INSERT"
                    } else {
                        "DELETE"
                    };
                    ops.push(format!("{verb} DATA {{ {body} }}"));
                }
                upd(&s, &format!("{PREFIX}{}", ops.join(" ; "))).expect("update");
                if rng.random_bool(0.7) {
                    step(&s, &mut c);
                    check(&s, &c, q, &format!("seed {seed}: {}", ops.join(" ; ")));
                }
            }
            step(&s, &mut c);
            check(&s, &c, q, &format!("seed {seed} at the end"));
        }
    }
    generated(generator::cases(160), false);
}

/// The generated cases of [`random_histories_follow_the_oracle`] read by random readers
/// over their masked snapshots: graphs left out, and protections by predicate and by
/// the data.
#[test]
fn random_histories_follow_the_masked_oracle() {
    generated(generator::cases(120), true);
}

/// A generated case: its query, starting data, reader and history.
struct Case {
    seed: u64,
    query: String,
    data: String,
    access: Option<(Arc<GraphAccess>, String)>,
    steps: Vec<Step>,
}

impl Case {
    /// The case of `seed`; masked cases draw from seeds of their own.
    fn new(seed: u64, masked: bool) -> Case {
        let mut rng = StdRng::seed_from_u64(if masked { seed | 1 << 32 } else { seed });
        let query = QueryGen::new(&mut rng).query();
        let data = generator::data(&mut rng);
        let access = masked.then(|| generator::access(&mut rng));
        let n = rng.random_range(4..12);
        let steps = generator::history(&mut rng, n);
        Case {
            seed,
            query,
            data,
            access,
            steps,
        }
    }

    fn describe(&self, steps: &[Step], why: &str) -> String {
        let mut out = format!(
            "seed {} (SPARKLES_INCR_GEN_SEED={} SPARKLES_INCR_GEN_CASES=1)\nquery: {}\ndata: {}\n",
            self.seed, self.seed, self.query, self.data
        );
        if let Some((_, d)) = &self.access {
            out.push_str(&format!("reader: {d}\n"));
        }
        for s in steps {
            out.push_str(&format!("  {s:?}\n"));
        }
        out.push_str(why);
        out
    }
}

/// What running a case found.
enum Ran {
    /// the circuit followed the oracle; `true` when it was reset at some commit
    Followed(bool),
    /// the compiler refused the query, with the reason
    Refused(String),
}

/// Rows of a circuit's result, or the reason they are not a result.
fn try_result(c: &Circuit) -> Result<Vec<String>, String> {
    if let Some((_, w)) = c.rows().iter().find(|(_, w)| *w <= 0) {
        return Err(format!("a weight {w} in the result"));
    }
    Ok(result(c))
}

/// Run `case`'s query through `steps`, comparing the circuit with the oracle at every
/// check. A panic counts as a failure, so that a failing case can be shrunk.
fn run_case(case: &Case, steps: &[Step]) -> Result<Ran, String> {
    let access = case.access.as_ref().map(|(a, _)| a.clone());
    let run = || -> Result<Ran, String> {
        let s = Store::in_memory(StoreOptions::default());
        upd(&s, &format!("{PREFIX}{}", case.data)).map_err(|e| format!("data: {e}"))?;
        let parsed = sparql::parse_query(&format!("{PREFIX}{}", case.query), None, &[])
            .map_err(|e| format!("the generator wrote a query that does not parse: {e}"))?;
        let whole = super::runtime::whole_reason(access.as_ref());
        let compiled = match compile(&parsed, whole) {
            Ok(c) => c,
            Err(e) => return Ok(Ran::Refused(e.to_string())),
        };
        let mut c = Circuit::new(compiled, access.clone());
        c.build(s.snapshot(), &Control::none())
            .map_err(|e| format!("build: {e}"))?;
        let compare = |c: &Circuit, at: &str| -> Result<(), String> {
            let mut want = oracle_as(&s, &case.query, &c.columns(), c.kind, access.as_ref());
            let mut got = try_result(c)?;
            // REDUCED may drop some duplicates or none, and the circuit drops all; the
            // generator writes it only on the outer query, so the sets compare
            if case.query.contains("REDUCED") {
                want.dedup();
                got.dedup();
            }
            if got != want {
                return Err(format!(
                    "{at}: the circuit has\n    {got:?}\nthe oracle has\n    {want:?}\nplan: {:#?}",
                    c.plan()
                ));
            }
            Ok(())
        };
        compare(&c, "after the build")?;
        let mut reset = false;
        for (i, step) in steps.iter().enumerate() {
            match step {
                Step::Update(u) => {
                    upd(&s, &format!("{PREFIX}{u}")).map_err(|e| format!("update {u}: {e}"))?;
                }
                Step::Compact => {
                    s.compact().map_err(|e| format!("compact: {e}"))?;
                }
                Step::Check => {
                    let d = DeltaSet::read(&s, c.applied, &Control::none());
                    match c.advance(&d, &Control::none()) {
                        Ok(Advance::Reset(_)) => reset = true,
                        Ok(_) => {}
                        Err(e) => return Err(format!("step {i}: advance: {e}")),
                    }
                    compare(&c, &format!("step {i}"))?;
                }
            }
        }
        Ok(Ran::Followed(reset))
    };
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)) {
        Ok(r) => r,
        Err(p) => Err(format!(
            "panicked: {}",
            p.downcast_ref::<String>()
                .map(String::as_str)
                .or_else(|| p.downcast_ref::<&str>().copied())
                .unwrap_or("?")
        )),
    }
}

/// The shortest history found by removing one step at a time that still fails, with
/// its failure. The final check stays.
fn shrink(case: &Case, mut steps: Vec<Step>, mut why: String) -> (Vec<Step>, String) {
    let mut changed = true;
    while changed {
        changed = false;
        let mut i = 0;
        while i + 1 < steps.len() {
            let mut fewer = steps.clone();
            fewer.remove(i);
            match run_case(case, &fewer) {
                Err(e) => {
                    steps = fewer;
                    why = e;
                    changed = true;
                }
                Ok(_) => i += 1,
            }
        }
    }
    (steps, why)
}

/// Run `n` generated cases, read by every graph or (`masked`) by random readers, and
/// fail with every divergence, each shrunk to a short history.
fn generated(n: usize, masked: bool) {
    let first = generator::first_seed();
    let (mut followed, mut resets, mut refused) = (0usize, 0usize, Vec::new());
    let mut failures = Vec::new();
    for seed in first..first + n as u64 {
        let case = Case::new(seed, masked);
        match run_case(&case, &case.steps) {
            Ok(Ran::Followed(reset)) => {
                followed += 1;
                resets += reset as usize;
            }
            Ok(Ran::Refused(why)) => refused.push(why),
            Err(why) => {
                let (steps, why) = shrink(&case, case.steps.clone(), why);
                failures.push(case.describe(&steps, &why));
            }
        }
    }
    eprintln!(
        "generated cases{}: {followed} followed the oracle ({resets} with a reset), {} refused, {} diverged",
        if masked { " (masked)" } else { "" },
        refused.len(),
        failures.len()
    );
    assert!(
        failures.is_empty(),
        "{} of {n} generated cases diverged:\n\n{}",
        failures.len(),
        failures.join("\n\n")
    );
    // the generator stays inside the fragment: most of its queries compile
    assert!(
        followed * 4 >= n * 3,
        "only {followed} of {n} generated queries compiled; refused: {refused:#?}"
    );
}

/// `GROUP_CONCAT` and `SAMPLE` have more than one answer per snapshot. The circuit's
/// `GROUP_CONCAT` lists the values the engine lists, in another order, and its `SAMPLE`
/// is one of the group's values and stays while the group holds it.
#[test]
fn concat_and_sample_follow_the_oracle_up_to_order() {
    let concat = "SELECT ?t (GROUP_CONCAT(?l; SEPARATOR=\"|\") AS ?ls) (GROUP_CONCAT(DISTINCT ?a) AS ?as) (GROUP_CONCAT(STR(?a)) AS ?ss) WHERE { ?p :memberOf ?t OPTIONAL { ?p rdfs:label ?l } OPTIONAL { ?p :age ?a } } GROUP BY ?t";
    let sample = "SELECT ?t (SAMPLE(?p) AS ?one) WHERE { ?p :memberOf ?t } GROUP BY ?t";
    let members = "SELECT ?t ?p WHERE { ?p :memberOf ?t }";
    let canon_concat = |rows: Vec<String>| -> Vec<String> {
        rows.into_iter()
            .map(|r| {
                // cells are quoted simple literals or UNDEF; the parts sort
                let mut cells: Vec<String> = Vec::new();
                let mut rest = r.as_str();
                while !rest.is_empty() {
                    let (cell, tail) = if let Some(q) = rest.strip_prefix('"') {
                        let end = q.find('"').expect("a closing quote");
                        let mut parts: Vec<&str> = q[..end].split(['|', ' ']).collect();
                        parts.sort_unstable();
                        (
                            format!("\"{}\"", parts.join(" ")),
                            q[end + 1..].trim_start(),
                        )
                    } else {
                        let end = rest.find(' ').unwrap_or(rest.len());
                        (rest[..end].to_string(), rest[end..].trim_start())
                    };
                    cells.push(cell);
                    rest = tail;
                }
                cells.join(" ")
            })
            .collect()
    };
    let s = store();
    let mut cc = circuit(&s, concat);
    let mut sc = circuit(&s, sample);
    let mut last: std::collections::HashMap<String, String> = Default::default();
    let mut check_both = |s: &Store, cc: &Circuit, sc: &Circuit, what: &str| {
        let want = canon_concat(oracle(s, concat, &cc.columns(), cc.kind));
        let got = canon_concat(result(cc));
        assert_eq!(got, want, "{what}: GROUP_CONCAT");
        let groups = oracle(s, members, &["t".into(), "p".into()], Kind::Select);
        let mut seen: std::collections::HashMap<String, String> = Default::default();
        for row in result(sc) {
            let (t, one) = row.split_once(' ').expect("two columns");
            assert!(
                groups.contains(&format!("{t} {one}")),
                "{what}: SAMPLE {one} is not a member of {t}"
            );
            if let Some(prev) = last.get(t)
                && groups.contains(&format!("{t} {prev}"))
            {
                assert_eq!(
                    one, prev,
                    "{what}: the sample of {t} changed while it remained"
                );
            }
            seen.insert(t.to_string(), one.to_string());
        }
        assert_eq!(
            seen.len(),
            groups
                .iter()
                .map(|g| g.split(' ').next().unwrap())
                .collect::<std::collections::HashSet<_>>()
                .len(),
            "{what}: one sample per group"
        );
        last = seen;
    };
    check_both(&s, &cc, &sc, "after the build");
    for u in UPDATES {
        upd(&s, &format!("{PREFIX}{u}")).expect("update");
        step(&s, &mut cc);
        step(&s, &mut sc);
        check_both(&s, &cc, &sc, u);
    }
    assert!(!cc.plan().has_recompute() && !sc.plan().has_recompute());
}

/// A `GROUP_CONCAT` with a separator the values do not hold lists the engine's parts,
/// each as often as the engine does, and an empty separator gives a string of the same
/// characters.
#[test]
fn concat_separators_follow_the_oracle() {
    let s = store();
    upd(
        &s,
        &format!(
            "{PREFIX}INSERT DATA {{ :a rdfs:label \"a one\" . :a rdfs:label \"a two\" . :b rdfs:label \"b one\" . :c rdfs:label \"c one\" . :d :memberOf :t1 . :d rdfs:label \"a one\" }}"
        ),
    )
    .expect("update");
    let parts = |cell: &str, sep: &str| -> Vec<String> {
        let inner = cell
            .strip_prefix('"')
            .and_then(|c| c.strip_suffix('"'))
            .unwrap_or(cell);
        let mut v: Vec<String> = if sep.is_empty() {
            inner.chars().map(|c| c.to_string()).collect()
        } else {
            inner.split(sep).map(str::to_string).collect()
        };
        v.sort();
        v
    };
    for (q, sep) in [
        (
            "SELECT ?t (GROUP_CONCAT(?l; SEPARATOR=\"|\") AS ?ls) WHERE { ?p :memberOf ?t . ?p rdfs:label ?l } GROUP BY ?t",
            "|",
        ),
        (
            "SELECT ?t (GROUP_CONCAT(?l; SEPARATOR=\"; \") AS ?ls) WHERE { ?p :memberOf ?t . ?p rdfs:label ?l } GROUP BY ?t",
            "; ",
        ),
        // the cells are N-Triples strings, so a tab separator shows as its escape
        (
            "SELECT ?t (GROUP_CONCAT(?l; SEPARATOR=\"\\t\") AS ?ls) WHERE { ?p :memberOf ?t . ?p rdfs:label ?l } GROUP BY ?t",
            "\\t",
        ),
        (
            "SELECT ?t (GROUP_CONCAT(DISTINCT ?l; SEPARATOR=\"|\") AS ?ls) WHERE { ?p :memberOf ?t . ?p rdfs:label ?l } GROUP BY ?t",
            "|",
        ),
        (
            "SELECT ?t (GROUP_CONCAT(?l; SEPARATOR=\"\") AS ?ls) WHERE { ?p :memberOf ?t . ?p rdfs:label ?l } GROUP BY ?t",
            "",
        ),
    ] {
        let mut c = circuit(&s, q);
        let compare = |c: &Circuit, what: &str| {
            let want: Vec<(String, Vec<String>)> = oracle(&s, q, &c.columns(), c.kind)
                .into_iter()
                .map(|r| {
                    let (t, cell) = r.split_once(' ').expect("two columns");
                    (t.to_string(), parts(cell, sep))
                })
                .collect();
            let got: Vec<(String, Vec<String>)> = result(c)
                .into_iter()
                .map(|r| {
                    let (t, cell) = r.split_once(' ').expect("two columns");
                    (t.to_string(), parts(cell, sep))
                })
                .collect();
            assert_eq!(got, want, "{what}: {q}");
            if sep.is_empty() {
                // the same characters in another order: every part of the engine's
                // string is a part of the circuit's
                let engine = oracle(&s, q, &c.columns(), c.kind);
                let labels = oracle(
                    &s,
                    "SELECT ?t ?l WHERE { ?p :memberOf ?t . ?p rdfs:label ?l }",
                    &["t".into(), "l".into()],
                    Kind::Select,
                );
                for (row, erow) in result(c).iter().zip(&engine) {
                    let (t, cell) = row.split_once(' ').expect("two columns");
                    assert_eq!(t, erow.split_once(' ').expect("two columns").0);
                    for l in labels
                        .iter()
                        .filter_map(|x| x.strip_prefix(&format!("{t} ")))
                    {
                        let part = l.trim_matches('"');
                        assert!(cell.contains(part), "{what}: {cell} lacks {part}");
                    }
                }
            }
        };
        compare(&c, "after the build");
        for u in [
            "INSERT DATA { :e :memberOf :t1 . :e rdfs:label \"e one\" }",
            "DELETE DATA { :a rdfs:label \"a one\" }",
            "INSERT DATA { :b rdfs:label \"a two\" }",
            "DELETE DATA { :d rdfs:label \"a one\" }",
        ] {
            upd(&s, &format!("{PREFIX}{u}")).expect("update");
            step(&s, &mut c);
            compare(&c, u);
        }
    }
}

/// Conditions and aggregates that a review found diverging from the engine: a graph
/// grant hides a graph from an `EXISTS`, values the order does not tell apart survive a
/// compaction and tie as the engine ties them, a `SAMPLE` survives a replacement of its
/// row within one commit, and a graph's existence, an ARQ special graph, a property
/// function and an `EXISTS` inside an aggregate's argument touch a condition.
#[test]
fn review_findings_of_item_418_follow_the_oracle() {
    const XSD: &str = "PREFIX xsd: <http://www.w3.org/2001/XMLSchema#> ";
    let fresh = || Store::in_memory(StoreOptions::default());
    let run = |q: &str, before: &[&str], after: &[&str]| {
        let s = fresh();
        for u in before {
            upd(&s, &format!("{PREFIX}{XSD}{u}")).expect("update");
        }
        let mut c = circuit(&s, &format!("{XSD}{q}"));
        check(&s, &c, &format!("{XSD}{q}"), "after the build");
        for u in after {
            upd(&s, &format!("{PREFIX}{XSD}{u}")).expect("update");
            step(&s, &mut c);
            check(&s, &c, &format!("{XSD}{q}"), u);
        }
    };
    // a graph's existence
    run(
        "SELECT ?x WHERE { VALUES ?x { :a } FILTER(EXISTS { GRAPH ?g {} } || false) }",
        &[],
        &[
            "INSERT DATA { GRAPH :g { :s :p :o } }",
            "DELETE DATA { GRAPH :g { :s :p :o } }",
        ],
    );
    // a body that matches without a quad has a solution for every graph
    run(
        "SELECT ?x WHERE { VALUES ?x { :a } FILTER(EXISTS { GRAPH ?g { OPTIONAL { :s :p :o } } } || false) }",
        &[],
        &[
            "INSERT DATA { GRAPH :g { :unrelated :q :o } }",
            "DELETE DATA { GRAPH :g { :unrelated :q :o } }",
        ],
    );
    // an EXISTS in a FOLD and in an ORDER BY of the condition's subquery
    run(
        "SELECT ?x WHERE { VALUES ?x { :a } FILTER(EXISTS { { SELECT (FOLD(IF(EXISTS { :s :p :o }, 1, 0)) AS ?l) WHERE {} } FILTER(STR(?l) = \"[1]\") } || false) }",
        &[],
        &["INSERT DATA { :s :p :o }", "DELETE DATA { :s :p :o }"],
    );
    run(
        "SELECT ?x WHERE { VALUES ?x { :a } FILTER(EXISTS { { SELECT ?y WHERE { VALUES ?y { 1 2 } } ORDER BY IF(EXISTS { :s :p :o }, ?y, -?y) LIMIT 1 } FILTER(?y = 1) } || false) }",
        &[],
        &["INSERT DATA { :s :p :o }", "DELETE DATA { :s :p :o }"],
    );
    // an EXISTS inside an aggregate's argument and a HAVING of the condition's subquery
    run(
        "SELECT ?x WHERE { VALUES ?x { :a } FILTER(EXISTS { SELECT (SUM(IF(EXISTS { :s :p :o }, 1, 0)) AS ?n) WHERE {} HAVING(SUM(IF(EXISTS { :s :p :o }, 1, 0)) > 0) } || false) }",
        &[],
        &["INSERT DATA { :s :p :o }", "DELETE DATA { :s :p :o }"],
    );
    // a property function reads other predicates
    run(
        "SELECT ?x WHERE { VALUES ?x { :a } FILTER(EXISTS { :l <http://jena.apache.org/ARQ/list#member> :a } || false) }",
        &[],
        &[
            "INSERT DATA { :l <http://www.w3.org/1999/02/22-rdf-syntax-ns#first> :a ; <http://www.w3.org/1999/02/22-rdf-syntax-ns#rest> <http://www.w3.org/1999/02/22-rdf-syntax-ns#nil> }",
        ],
    );
    // an ARQ special graph reads the named graphs
    run(
        "SELECT ?x WHERE { VALUES ?x { :a } FILTER(EXISTS { GRAPH <urn:x-arq:UnionGraph> { :s :p :o } } || false) }",
        &[],
        &["INSERT DATA { GRAPH :g { :s :p :o } }"],
    );
    // MIN and MAX tie as the engine ties, on the first value
    run(
        "SELECT (MIN(?v) AS ?lo) (MAX(?v) AS ?hi) WHERE { ?p :v ?v }",
        &["INSERT DATA { :a :v \"01\"^^xsd:integer . :b :v \"001\"^^xsd:integer }"],
        &["INSERT DATA { :c :v \"+1\"^^xsd:integer }"],
    );
    // values the order does not tell apart keep their counts across a compaction
    for a in ["01", "001", "+1"] {
        for b in ["001", "+1", "0001"] {
            if a == b {
                continue;
            }
            let s = fresh();
            upd(
                &s,
                &format!("{PREFIX}{XSD}INSERT DATA {{ :a :v \"{a}\"^^xsd:integer }}"),
            )
            .unwrap();
            upd(
                &s,
                &format!("{PREFIX}{XSD}INSERT DATA {{ :b :v \"{b}\"^^xsd:integer }}"),
            )
            .unwrap();
            let q = format!(
                "{XSD}SELECT (COUNT(?v) AS ?n) (GROUP_CONCAT(?v) AS ?s) WHERE {{ ?p :v ?v }}"
            );
            let mut c = circuit(&s, &q);
            s.compact().unwrap();
            step(&s, &mut c);
            upd(
                &s,
                &format!("{PREFIX}{XSD}DELETE DATA {{ :a :v \"{a}\"^^xsd:integer }}"),
            )
            .unwrap();
            step(&s, &mut c);
            check(
                &s,
                &c,
                &q,
                &format!("{a} and {b} after a compaction and a delete"),
            );
        }
    }
    // a SAMPLE keeps its value through a replacement of its row in one commit
    let s = fresh();
    upd(&s, &format!("{PREFIX}INSERT DATA {{ :p :v 2 }}")).unwrap();
    let q = "SELECT (SAMPLE(?v) AS ?s) WHERE { ?p :v ?v }";
    let mut c = circuit(&s, q);
    upd(&s, &format!("{PREFIX}INSERT DATA {{ :q :v 1 }}")).unwrap();
    step(&s, &mut c);
    let before = result(&c);
    let mut holder = ":p".to_string();
    for i in 0..20 {
        upd(
            &s,
            &format!("{PREFIX}DELETE DATA {{ {holder} :v 2 }} ; INSERT DATA {{ :r{i} :v 2 }}"),
        )
        .unwrap();
        holder = format!(":r{i}");
        step(&s, &mut c);
        assert_eq!(result(&c), before, "the value 2 remained in the group");
    }
    // an EXISTS reads what the circuit's principal reads
    {
        use sparkles_core::access::{GraphRule, Graphs};
        let s = fresh();
        upd(
            &s,
            &format!("{PREFIX}INSERT DATA {{ GRAPH :hidden {{ :s :p :o }} }}"),
        )
        .unwrap();
        let a = Arc::new(GraphAccess::graphs(
            Graphs::Only(GraphRule::new(["default"], &[])),
            Graphs::none(),
        ));
        let q = "SELECT ?x WHERE { VALUES ?x { :a } FILTER(EXISTS { GRAPH :hidden { :s :p :o } } || false) }";
        let parsed = sparql::parse_query(&format!("{PREFIX}{q}"), None, &[]).unwrap();
        let mut c = Circuit::new(compile(&parsed, None).unwrap(), Some(a.clone()));
        c.build(s.snapshot(), &Control::none()).unwrap();
        assert!(
            c.plan()
                .children
                .iter()
                .any(|n| n.operator == "ExistsFilter")
                || c.plan().operator == "ExistsFilter"
        );
        let want = oracle_as(&s, q, &c.columns(), c.kind, Some(&a));
        assert_eq!(result(&c), want, "a hidden graph reached an EXISTS");
    }
    // an EXISTS keeps the pass's deadline and memory budget
    {
        let s = fresh();
        let q = "SELECT ?x WHERE { VALUES ?x { :a } FILTER(EXISTS { SELECT (MAX(?y) AS ?m) WHERE { VALUES ?y { 1 2 3 } } } || false) }";
        let parsed = sparql::parse_query(&format!("{PREFIX}{q}"), None, &[]).unwrap();
        let mut c = Circuit::new(compile(&parsed, None).unwrap(), None);
        c.max_memory_bytes = Some(1);
        let one_off = sparql::query(
            s.snapshot(),
            &format!("{PREFIX}{q}"),
            &QueryOptions {
                no_cache: true,
                max_memory_bytes: Some(1),
                ..Default::default()
            },
        );
        assert!(one_off.is_err());
        assert!(
            c.build(s.snapshot(), &Control::none()).is_err(),
            "an EXISTS accepted a one-byte budget"
        );
        let mut c = Circuit::new(compile(&parsed, None).unwrap(), None);
        let mut ctl = Control::none();
        ctl.deadline = Some(std::time::Instant::now() - std::time::Duration::from_secs(1));
        assert!(
            c.build(s.snapshot(), &ctl).is_err(),
            "an EXISTS accepted an expired deadline"
        );
    }
}

/// Queries whose circuits once missed changes or disagreed with the engine: each runs
/// from an empty store through its updates and is checked after every commit.
#[test]
fn edge_cases_follow_the_oracle() {
    let cases: &[(&str, &[&str])] = &[
        // a decimal sum past the decimal range is unbound
        (
            "SELECT (SUM(?v) AS ?s) WHERE { ?x :v ?v }",
            &[
                "INSERT DATA { :a :v 99999999999999999999.0 }",
                "INSERT DATA { :b :v 99999999999999999999.0 }",
                "DELETE DATA { :b :v 99999999999999999999.0 }",
                "INSERT DATA { :c :v 9223372036854775807 . :d :v 9223372036854775807 }",
            ],
        ),
        // decimal values that cancel out sum exactly
        (
            "SELECT (SUM(?v) AS ?s) (AVG(?v) AS ?m) WHERE { ?x :v ?v }",
            &[
                "INSERT DATA { :a :v 100000000000000000000.0 . :b :v -100000000000000000000.0 }",
                "INSERT DATA { :c :v 100000000000000000001.0 . :d :v -100000000000000000001.0 }",
            ],
        ),
        // the base IRI reaches expressions
        (
            "BASE <http://example.org/> SELECT (IRI(\"relative\") AS ?i) WHERE {}",
            &["INSERT DATA { :a :p 1 }"],
        ),
        // a property function's footprint covers the triples it reads
        (
            "PREFIX list: <http://jena.apache.org/ARQ/list#> SELECT ?x WHERE { :l list:member ?x }",
            &[
                "INSERT DATA { :l <http://www.w3.org/1999/02/22-rdf-syntax-ns#first> 1 ; <http://www.w3.org/1999/02/22-rdf-syntax-ns#rest> <http://www.w3.org/1999/02/22-rdf-syntax-ns#nil> }",
                "DELETE DATA { :l <http://www.w3.org/1999/02/22-rdf-syntax-ns#first> 1 } ; INSERT DATA { :l <http://www.w3.org/1999/02/22-rdf-syntax-ns#first> 2 }",
            ],
        ),
        // the empty path joins every node of the graph to itself
        (
            "SELECT ?s ?o WHERE { ?s :p* ?o }",
            &[
                "INSERT DATA { :a :other :b }",
                "DELETE DATA { :a :other :b }",
            ],
        ),
        // ORDER BY expressions are part of the footprint
        (
            "SELECT ?s WHERE { ?s :r ?x } ORDER BY DESC(EXISTS { ?s :q ?y }) LIMIT 1",
            &[
                "INSERT DATA { :a :r 1 . :b :r 1 . :a :q 1 }",
                "DELETE DATA { :a :q 1 } ; INSERT DATA { :b :q 1 }",
            ],
        ),
        // an empty group under a named graph needs the graph to exist
        (
            "SELECT ?n WHERE { GRAPH :g { BIND(1 AS ?n) } }",
            &[
                "INSERT DATA { GRAPH :g { :a :p 1 } }",
                "DELETE DATA { GRAPH :g { :a :p 1 } }",
            ],
        ),
        // graph enumeration follows the named graphs
        (
            "SELECT ?g WHERE { GRAPH ?g {} }",
            &[
                "INSERT DATA { GRAPH :g { :a :p 1 } }",
                "DELETE DATA { GRAPH :g { :a :p 1 } }",
            ],
        ),
        // a GRAPH inside GRAPH ?g: ?g ranges over every named graph, whatever the
        // inner GRAPH reads, so a graph the inner pattern never reads changes it
        (
            "SELECT ?g ?h ?o WHERE { GRAPH ?g { GRAPH ?h { ?s :p ?o } } }",
            &[
                "INSERT DATA { GRAPH :h { :a :p 1 } }",
                "INSERT DATA { GRAPH :x { :a :other 1 } }",
                "INSERT DATA { GRAPH :x { :b :p 2 } }",
                "DELETE DATA { GRAPH :x { :a :other 1 . :b :p 2 } }",
            ],
        ),
        (
            "SELECT ?g ?s WHERE { GRAPH ?g { ?s :q ?o GRAPH :h { ?s :p ?x } } }",
            &[
                "INSERT DATA { GRAPH :h { :a :p 1 } }",
                "INSERT DATA { GRAPH :x { :a :q 1 } }",
                "INSERT DATA { :a :q 2 }",
                "DELETE DATA { GRAPH :x { :a :q 1 } }",
            ],
        ),
        // a GRAPH inside a constant GRAPH reads only while the outer graph exists
        (
            "SELECT ?h ?o WHERE { GRAPH :x { GRAPH ?h { ?s :p ?o } } }",
            &[
                "INSERT DATA { GRAPH :h { :a :p 1 } }",
                "INSERT DATA { GRAPH :x { :b :q 1 } }",
                "DELETE DATA { GRAPH :x { :b :q 1 } }",
            ],
        ),
        // a template's blank node is one node per occurrence of a solution
        (
            "CONSTRUCT { [] :p ?o } WHERE { ?s :v ?o }",
            &[
                "INSERT DATA { :a :v 1 . :b :v 1 }",
                "DELETE DATA { :a :v 1 }",
                "INSERT DATA { :c :v 1 . :d :v 2 }",
            ],
        ),
    ];
    for (q, updates) in cases {
        let s = Store::in_memory(StoreOptions::default());
        let mut c = circuit(&s, q);
        check(&s, &c, q, "after the build");
        for u in *updates {
            upd(&s, &format!("{PREFIX}{u}")).expect("update");
            step(&s, &mut c);
            check(&s, &c, q, u);
        }
    }
    // the two occurrences of one solution give two triples
    let s = Store::in_memory(StoreOptions::default());
    let q = "CONSTRUCT { [] :p ?o } WHERE { VALUES ?o { 1 1 } }";
    let c = circuit(&s, q);
    check(&s, &c, q, "after the build");
    assert_eq!(result(&c).len(), 2);
}

/// The inner node of a path takes a hidden name that no query variable can take, so a
/// query variable named like the compiler's old prefix keeps its own binding.
#[test]
fn a_path_node_never_meets_a_query_variable() {
    let s = Store::in_memory(StoreOptions::default());
    upd(
        &s,
        &format!("{PREFIX}INSERT DATA {{ :a :p :m . :m :q :o . :a :r :z }}"),
    )
    .expect("update");
    // the parser turns a plain sequence into triples, so an alternative keeps it a path
    let q = "SELECT ?s ?__incr1 WHERE { ?s (:p/:q)|:none ?o . ?s :r ?__incr1 }";
    let mut c = circuit(&s, q);
    check(&s, &c, q, "build");
    assert_eq!(result(&c), ["<http://ex/a> <http://ex/z>"]);
    upd(
        &s,
        &format!("{PREFIX}INSERT DATA {{ :b :p :n . :n :q :o . :b :r :y }}"),
    )
    .expect("update");
    step(&s, &mut c);
    check(&s, &c, q, "after an insert");
}

/// A zero-length path from a term an outer pattern binds matches that term, even when
/// it is no node of the active graph. `EXISTS` substitutes the outer row, so its
/// answer differs from a join of the pattern evaluated alone. `OPTIONAL` joins, so a
/// term that is no node of the graph finds no match. The expected rows come from
/// `arq --engine=ref` (Jena 6.2) over the data after the third update, and the
/// generator found the first case at seed 5897.
#[test]
fn zero_length_paths_follow_the_oracle() {
    let updates = [
        "INSERT DATA { GRAPH :g2 { :a :knows :d } . :a :left false . :d :left true . :d rdfs:label \"y\" . :d rdfs:label 1 . GRAPH :g2 { :d :knows :b } }",
        "INSERT DATA { :d rdfs:label \"x\"@en }",
        "INSERT DATA { :a :knows :e } ; INSERT DATA { :a rdfs:label 1 }",
        "DELETE DATA { GRAPH :g2 { :a :knows :d . :d :knows :b } }",
        "INSERT DATA { GRAPH :g3 { :e :other 1 } }",
    ];
    let cases: &[(&str, &[&str])] = &[
        (
            "CONSTRUCT { ?v1 :out ?v1 } WHERE { ?v0 :knows? ?v1 . ?v2 rdfs:label \"x\"@en . FILTER NOT EXISTS { GRAPH ?v3 { ?v1 :knows* ?v4 } } }",
            &[],
        ),
        (
            "SELECT ?x WHERE { ?a :knows ?x FILTER NOT EXISTS { GRAPH ?g { ?x :knows* ?y } } }",
            &[],
        ),
        (
            "SELECT ?x WHERE { ?a :knows ?x FILTER NOT EXISTS { GRAPH ?g { ?x :knows? ?y } } }",
            &[],
        ),
        (
            "SELECT ?x WHERE { ?a :knows ?x FILTER EXISTS { GRAPH ?g { ?x :knows* ?y } } }",
            &["<http://ex/e>"],
        ),
        (
            "SELECT ?x WHERE { ?a :knows ?x FILTER EXISTS { GRAPH ?g { ?x :knows? ?y } } }",
            &["<http://ex/e>"],
        ),
        (
            "SELECT ?x WHERE { ?a :knows ?x FILTER NOT EXISTS { GRAPH :g2 { ?x :knows* ?y } } }",
            &[],
        ),
        (
            "SELECT ?x WHERE { ?a :knows ?x FILTER NOT EXISTS { GRAPH :nope { ?x :knows* ?y } } }",
            &["<http://ex/e>"],
        ),
        (
            "SELECT ?x WHERE { ?a :knows ?x FILTER EXISTS { GRAPH :nope { ?x :knows? ?y } } }",
            &[],
        ),
        (
            "SELECT ?x WHERE { GRAPH :g2 { ?a :knows ?x } FILTER NOT EXISTS { ?x :knows* ?y } }",
            &[],
        ),
        (
            "SELECT ?x WHERE { GRAPH :g2 { ?a :knows ?x } FILTER EXISTS { ?x :knows? ?y } }",
            &["<http://ex/b>", "<http://ex/d>"],
        ),
        (
            "SELECT ?x WHERE { VALUES ?x { :zz } FILTER NOT EXISTS { ?x :knows? ?y } }",
            &[],
        ),
        (
            "SELECT ?x WHERE { ?a :knows ?x FILTER NOT EXISTS { GRAPH ?g { ?y :knows* ?x } } }",
            &[],
        ),
        (
            "SELECT ?x ?g ?y WHERE { ?a :knows ?x OPTIONAL { GRAPH ?g { ?x :knows* ?y } } }",
            &["<http://ex/e> UNDEF UNDEF"],
        ),
        (
            "SELECT ?x ?y WHERE { GRAPH :g2 { ?a :knows ?x } OPTIONAL { ?x :knows? ?y } }",
            &["<http://ex/b> UNDEF", "<http://ex/d> <http://ex/d>"],
        ),
        (
            "SELECT ?g ?y WHERE { GRAPH ?g { :e :knows* ?y } }",
            &["<http://ex/g2> <http://ex/e>"],
        ),
        ("SELECT ?y WHERE { GRAPH :nope { :e :knows* ?y } }", &[]),
        (
            "SELECT ?g ?s ?o WHERE { GRAPH ?g { ?s :knows? ?o } }",
            &[
                "<http://ex/g2> <http://ex/a> <http://ex/a>",
                "<http://ex/g2> <http://ex/a> <http://ex/d>",
                "<http://ex/g2> <http://ex/b> <http://ex/b>",
                "<http://ex/g2> <http://ex/d> <http://ex/b>",
                "<http://ex/g2> <http://ex/d> <http://ex/d>",
            ],
        ),
    ];
    let mut wrong = Vec::new();
    for (q, want) in cases {
        let s = Store::in_memory(StoreOptions::default());
        let mut c = circuit(&s, q);
        let mut what = vec!["after the build"];
        what.extend(updates);
        for (i, u) in what.iter().enumerate() {
            if i > 0 {
                upd(&s, &format!("{PREFIX}{u}")).expect("update");
                step(&s, &mut c);
            }
            let got = result(&c);
            let oracle = oracle(&s, q, &c.columns(), c.kind);
            if got != oracle {
                wrong.push(format!(
                    "{q}\n  {u}: the circuit has {got:?}, the engine {oracle:?}"
                ));
            }
            if i == 3 && oracle != *want {
                wrong.push(format!(
                    "{q}\n  the engine has {oracle:?}, the reference {want:?}"
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A rebuild starts the operators' state from nothing.
#[test]
fn a_rebuild_clears_the_operators_state() {
    for q in [
        "SELECT ?s WHERE { VALUES ?k { 1 } ?s :p ?k }",
        "SELECT ?s WHERE { ?s :p ?k MINUS { VALUES ?k { 2 } } }",
        "CONSTRUCT { [] :p ?k } WHERE { ?s :p ?k }",
    ] {
        let s = Store::in_memory(StoreOptions::default());
        upd(&s, &format!("{PREFIX}INSERT DATA {{ :a :p 1 }}")).unwrap();
        let mut c = circuit(&s, q);
        c.reset(&DeltaSet::at(s.snapshot()), &Control::none())
            .unwrap();
        check(&s, &c, q, "after the rebuild");
        upd(&s, &format!("{PREFIX}INSERT DATA {{ :b :p 1 }}")).unwrap();
        step(&s, &mut c);
        check(&s, &c, q, "after an insert");
        upd(&s, &format!("{PREFIX}DELETE DATA {{ :a :p 1 }}")).unwrap();
        step(&s, &mut c);
        check(&s, &c, q, "after a delete");
    }
}

/// Divergences the generator found where the engine, the oracle, drops rows that the
/// SPARQL semantics give and the circuits keep, shrunk to a few quads. With
/// `SPARKLES_INCR_GEN_CASES` above 2451 the generated cases reach the first (seed
/// 2451), and the masked ones above 389 reach the second (seed 389).
#[test]
#[ignore = "the engine drops these rows; the circuits answer them correctly"]
fn generator_found_engine_divergences() {
    let cases: &[(&str, &str, &[&str])] = &[
        // an equality between a variable of each UNION branch, over a join that binds
        // both in one row
        (
            "INSERT DATA { :a :p 1 . :a :q 1 . :c :r :a }",
            "SELECT ?x ?y ?z WHERE { { ?x :p 1 } UNION { ?y :q 1 } ?z :r ?x FILTER(sameTerm(?x, ?y)) }",
            &["<http://ex/a> <http://ex/a> <http://ex/c>"],
        ),
        // a filter on a variable that VALUES leaves unbound and a path binds
        (
            "INSERT DATA { :c :knows :e }",
            "SELECT ?x ?y WHERE { VALUES ?x { UNDEF } ?x :knows+ ?y FILTER(BOUND(?x)) }",
            &["<http://ex/c> <http://ex/e>"],
        ),
    ];
    for (data, q, want) in cases {
        let s = Store::in_memory(StoreOptions::default());
        upd(&s, &format!("{PREFIX}{data}")).unwrap();
        let c = circuit(&s, q);
        assert_eq!(result(&c), *want, "the circuit: {q}");
        check(&s, &c, q, "the engine");
    }
}

/// A correlated EXISTS that a view evaluates for each changed row pulls the pattern only
/// to its first solution, as a query does (item 980). The pattern answers a product of a
/// million rows, which the view's memory budget does not hold and its first rows fit.
#[test]
fn a_view_asks_a_correlated_exists_for_its_first_solution() {
    let s = Store::in_memory(StoreOptions::default());
    let mut data = String::from("<http://ex/a> <http://ex/age> 30 .\n");
    for i in 0..1_000 {
        data.push_str(&format!(
            "<http://ex/x{i}> <http://ex/p> <http://ex/y{i}> .\n"
        ));
        data.push_str(&format!(
            "<http://ex/z{i}> <http://ex/q> <http://ex/w{i}> .\n"
        ));
    }
    s.load(&[sparkles_core::io::Source::from_bytes(
        data.into_bytes(),
        RdfFormat::Turtle,
        None,
    )])
    .unwrap();
    let q =
        "SELECT ?p ?a WHERE { ?p :age ?a FILTER EXISTS { ?x :p ?y . ?z :q ?w FILTER(?a > 0) } }";
    let parsed = sparql::parse_query(&format!("{PREFIX}{q}"), None, &[]).expect("parse");
    let mut c = Circuit::new(compile(&parsed, None).expect("compile"), None);
    c.max_memory_bytes = Some(4 << 20);
    c.build(s.snapshot(), &Control::none()).expect("build");
    assert_eq!(result(&c).len(), 1);
    sparql::update::update(
        &s,
        "INSERT DATA { <http://ex/b> <http://ex/age> 40 }",
        &QueryOptions::default(),
    )
    .unwrap();
    step(&s, &mut c);
    assert_eq!(result(&c).len(), 2);
}

#[test]
fn exists_with_ordered_reduced_slice_on_shared_var_matches_oracle() {
    let s = Store::in_memory(StoreOptions::default());
    upd(&s, &format!("{PREFIX}INSERT DATA {{ :a :p 1 . :b :p 2 }}")).unwrap();
    for q in [
        "SELECT ?x WHERE { ?s :p ?x FILTER EXISTS { { SELECT REDUCED ?x WHERE { VALUES ?x { 1 2 2 } } ORDER BY ?x LIMIT 1 OFFSET 1 } } }",
        "SELECT ?x WHERE { ?s :p ?x FILTER NOT EXISTS { { SELECT REDUCED ?x WHERE { VALUES ?x { 1 2 2 } } ORDER BY ?x LIMIT 1 OFFSET 1 } } }",
        "SELECT ?x WHERE { ?s :p ?x FILTER EXISTS { { SELECT DISTINCT ?x WHERE { VALUES ?x { 1 2 2 } } ORDER BY ?x LIMIT 1 OFFSET 1 } } }",
    ] {
        let mut c = circuit(&s, q);
        check(&s, &c, q, "after build");
        upd(&s, &format!("{PREFIX}INSERT DATA {{ :c :p 3 }}")).unwrap();
        step(&s, &mut c);
        check(&s, &c, q, "after insert");
        upd(&s, &format!("{PREFIX}DELETE DATA {{ :b :p 2 }}")).unwrap();
        step(&s, &mut c);
        check(&s, &c, q, "after delete");
    }
}

/// Incremental views using the shared `Accumulator` trait agree with fresh SPARQL queries
/// across inserts, updates, deletes, retractions to zero, numeric promotions and demotions,
/// `DISTINCT`, `MIN`/`MAX`/`SAMPLE` retractions, `BIND`-computed local arguments, all
/// `AggregateErrors` readings, compactions, and checkpoint round-trips (item 1073).
#[test]
fn view_aggregates_agree_with_fresh_queries_across_inserts_updates_and_deletes() {
    use sparkles_core::sparql::AggregateErrors;

    const XSD: &str = "PREFIX xsd: <http://www.w3.org/2001/XMLSchema#> ";

    let oracle_with_mode = |store: &Store, q: &str, cols: &[String], mode: AggregateErrors| {
        let r = sparql::query(
            store.snapshot(),
            &format!("{PREFIX}{XSD}{q}"),
            &QueryOptions {
                no_cache: true,
                aggregate_errors: Some(mode),
                ..Default::default()
            },
        )
        .expect("oracle query");
        let idx: Vec<usize> = cols
            .iter()
            .map(|c| r.variables().iter().position(|v| v == c).expect("column"))
            .collect();
        let mut out: Vec<String> = r
            .test_application_rows()
            .iter()
            .map(|row| {
                idx.iter()
                    .map(|&i| canon(&row[i]))
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect();
        out.sort();
        out
    };

    let build_with_mode = |store: &Store, q: &str, mode: AggregateErrors| -> Circuit {
        let parsed = sparql::parse_query(&format!("{PREFIX}{XSD}{q}"), None, &[]).expect("parse");
        let mut c = Circuit::new(compile(&parsed, None).expect("compile"), None);
        c.aggregate_errors = Some(mode);
        c.build(store.snapshot(), &Control::none()).expect("build");
        c
    };

    let check_mode = |store: &Store, c: &Circuit, q: &str, mode: AggregateErrors, what: &str| {
        let got = result(c);
        let want = oracle_with_mode(store, q, &c.columns(), mode);
        assert_eq!(got, want, "{mode} {what}: {q}");
    };

    // 1. Grouped & implicit COUNT, COUNT(DISTINCT *), COUNT(DISTINCT ?v), SUM, SUM(DISTINCT),
    //    AVG, AVG(DISTINCT), MIN, MAX across inserts, updates, deletes, retractions to zero,
    //    group removal/re-insertion (slot swap_remove), and numeric type promotions/demotions.
    let queries = [
        "SELECT ?g (COUNT(*) AS ?c) (COUNT(DISTINCT *) AS ?cd) (COUNT(?v) AS ?cv) (COUNT(DISTINCT ?v) AS ?cvd) (SUM(?v) AS ?s) (SUM(DISTINCT ?v) AS ?sd) (AVG(?v) AS ?a) (AVG(DISTINCT ?v) AS ?ad) (MIN(?v) AS ?lo) (MAX(?v) AS ?hi) WHERE { ?x :g ?g OPTIONAL { ?x :v ?v } } GROUP BY ?g",
        "SELECT (COUNT(*) AS ?c) (COUNT(DISTINCT *) AS ?cd) (COUNT(?v) AS ?cv) (COUNT(DISTINCT ?v) AS ?cvd) (SUM(?v) AS ?s) (SUM(DISTINCT ?v) AS ?sd) (AVG(?v) AS ?a) (AVG(DISTINCT ?v) AS ?ad) (MIN(?v) AS ?lo) (MAX(?v) AS ?hi) WHERE { ?x :g ?g OPTIONAL { ?x :v ?v } }",
        // BIND-computed Tag::Local aggregate argument
        "SELECT ?g (SUM(?w) AS ?s) (AVG(?w) AS ?a) (MIN(?lbl) AS ?lo) (MAX(?lbl) AS ?hi) WHERE { ?x :g ?g . ?x :v ?v BIND(?v + 0.25 AS ?w) BIND(CONCAT(\"k-\", STR(?v)) AS ?lbl) } GROUP BY ?g",
    ];
    let updates = [
        "INSERT DATA { :a :g :g1 ; :v 10 . :b :g :g1 ; :v 10 . :c :g :g1 ; :v 20 . :d :g :g2 ; :v 5 }",
        // promote g1 to decimal, then float, then double
        "INSERT DATA { :e :g :g1 ; :v 2.5 }",
        "INSERT DATA { :f :g :g1 ; :v \"1.5\"^^xsd:float }",
        "INSERT DATA { :h :g :g1 ; :v 0.5e0 }",
        // demote g1 back through float -> decimal -> integer
        "DELETE DATA { :h :g :g1 ; :v 0.5e0 }",
        "DELETE DATA { :f :g :g1 ; :v \"1.5\"^^xsd:float }",
        "DELETE DATA { :e :g :g1 ; :v 2.5 }",
        // retract g1's max (20) and duplicate min (10)
        "DELETE DATA { :c :g :g1 ; :v 20 }",
        "DELETE DATA { :a :g :g1 ; :v 10 }",
        // remove g2 completely (slot swap_remove), add g3, then remove g1 completely
        "DELETE DATA { :d :g :g2 ; :v 5 }",
        "INSERT DATA { :i :g :g3 ; :v 100 . :j :g :g3 ; :v 200 }",
        "DELETE DATA { :b :g :g1 ; :v 10 }",
        // re-insert g1 and then retract everything to zero (empty implicit group!)
        "INSERT DATA { :k :g :g1 ; :v 7 }",
        "DELETE DATA { :i :g :g3 ; :v 100 . :j :g :g3 ; :v 200 . :k :g :g1 ; :v 7 }",
    ];
    fn has_group(n: &super::ops::PlanNode) -> bool {
        n.operator == "Group" || n.children.iter().any(has_group)
    }
    for q in queries {
        let s = Store::in_memory(StoreOptions::default());
        let mut c = build_with_mode(&s, q, AggregateErrors::Jena);
        assert!(
            has_group(&c.plan()),
            "expected Group operator in plan for {q}"
        );
        check_mode(&s, &c, q, AggregateErrors::Jena, "empty build");
        let mut peak_bytes = 0u64;
        for (idx, u) in updates.iter().enumerate() {
            upd(&s, &format!("{PREFIX}{XSD}{u}")).unwrap();
            step(&s, &mut c);
            peak_bytes = peak_bytes.max(c.root.bytes());
            check_mode(&s, &c, q, AggregateErrors::Jena, u);
            // Mid-sequence checkpoint round-trip and compaction
            if idx == 3 || idx == 7 {
                let snap = s.snapshot();
                let encoded = c.encode(&snap).expect("encode");
                let parsed = sparql::parse_query(&format!("{PREFIX}{XSD}{q}"), None, &[]).unwrap();
                let mut restored = Circuit::new(compile(&parsed, None).unwrap(), None);
                restored.aggregate_errors = Some(AggregateErrors::Jena);
                restored.decode(&encoded, &snap).expect("decode");
                restored.set_applied(c.applied).unwrap();
                assert_eq!(
                    result(&restored),
                    result(&c),
                    "checkpoint round-trip at {idx}"
                );
                c = restored;
                s.compact().unwrap();
                step(&s, &mut c);
                check_mode(&s, &c, q, AggregateErrors::Jena, "after compact");
            }
        }
        assert!(peak_bytes > 0);
        // After all rows are deleted, non-implicit grouped state drops to 0 bytes.
        if q.contains("GROUP BY") {
            assert_eq!(c.root.bytes(), 0, "deleted groups release retained bytes");
        }
    }

    // 2. Integer sum overflowing i64 promoted by a double, then double retracted back to
    //    unbound overflowing integer sum, then one integer retracted back to i64::MAX.
    {
        let s = Store::in_memory(StoreOptions::default());
        let q = "SELECT (SUM(?v) AS ?s) (AVG(?v) AS ?a) WHERE { ?x :v ?v }";
        let mut c = build_with_mode(&s, q, AggregateErrors::Jena);
        for u in [
            "INSERT DATA { :a :v 9223372036854775807 . :b :v 9223372036854775807 }",
            "INSERT DATA { :c :v 1.0e0 }",
            "DELETE DATA { :c :v 1.0e0 }",
            "DELETE DATA { :b :v 9223372036854775807 }",
        ] {
            upd(&s, &format!("{PREFIX}{XSD}{u}")).unwrap();
            step(&s, &mut c);
            check_mode(&s, &c, q, AggregateErrors::Jena, u);
        }
    }

    // 3. Error propagation & retraction across all three AggregateErrors readings.
    for mode in AggregateErrors::ALL {
        let s = Store::in_memory(StoreOptions::default());
        let q = "SELECT ?g (MIN(?v) AS ?lo) (MAX(?v) AS ?hi) (SUM(?v) AS ?s) (AVG(?v) AS ?a) (AVG(DISTINCT ?v) AS ?ad) (GROUP_CONCAT(?v; SEPARATOR=\"|\") AS ?gc) (GROUP_CONCAT(DISTINCT ?v; SEPARATOR=\"|\") AS ?gcd) WHERE { ?x :g ?g OPTIONAL { ?x :v ?v } } GROUP BY ?g";
        let q_impl = "SELECT (MIN(?v) AS ?lo) (MAX(?v) AS ?hi) (AVG(?v) AS ?a) (AVG(DISTINCT ?v) AS ?ad) (GROUP_CONCAT(DISTINCT ?v; SEPARATOR=\"|\") AS ?gcd) WHERE { ?x :g ?g OPTIONAL { ?x :v ?v } }";
        let mut c = build_with_mode(&s, q, mode);
        let mut ci = build_with_mode(&s, q_impl, mode);
        check_mode(&s, &ci, q_impl, mode, "implicit empty");

        let steps = [
            // group with only unbound errors
            "INSERT DATA { :e1 :g :g1 . :e2 :g :g1 }",
            // add non-numeric string alongside errors
            "INSERT DATA { :s1 :g :g1 ; :v \"bad\" }",
            // retract the string -> back to only errors (Spec AVG -> 0)
            "DELETE DATA { :s1 :g :g1 ; :v \"bad\" }",
            // add valid numbers alongside errors
            "INSERT DATA { :n1 :g :g1 ; :v 2 . :n2 :g :g1 ; :v 6 }",
            // retract one error (still one error left)
            "DELETE DATA { :e1 :g :g1 }",
            // retract last error -> MIN/MAX/SUM/AVG/GROUP_CONCAT recover!
            "DELETE DATA { :e2 :g :g1 }",
            // retract all remaining rows -> implicit group returns to empty
            "DELETE DATA { :n1 :g :g1 ; :v 2 . :n2 :g :g1 ; :v 6 }",
        ];
        let norm_concat = |rows: Vec<String>, concat_cols: &[usize]| -> Vec<String> {
            let mut out: Vec<String> = rows
                .into_iter()
                .map(|row| {
                    let mut cols: Vec<String> = row.split(' ').map(String::from).collect();
                    for &ci_col in concat_cols {
                        if let Some(cell) = cols.get_mut(ci_col)
                            && let Some(inner) =
                                cell.strip_prefix('"').and_then(|s| s.strip_suffix('"'))
                        {
                            let mut parts: Vec<&str> = inner.split('|').collect();
                            parts.sort();
                            *cell = format!("\"{}\"", parts.join("|"));
                        }
                    }
                    cols.join(" ")
                })
                .collect();
            out.sort();
            out
        };
        for u in steps {
            upd(&s, &format!("{PREFIX}{XSD}{u}")).unwrap();
            step(&s, &mut c);
            step(&s, &mut ci);
            assert_eq!(
                norm_concat(result(&c), &[6, 7]),
                norm_concat(oracle_with_mode(&s, q, &c.columns(), mode), &[6, 7]),
                "{mode} grouped {u}"
            );
            assert_eq!(
                norm_concat(result(&ci), &[4]),
                norm_concat(oracle_with_mode(&s, q_impl, &ci.columns(), mode), &[4]),
                "{mode} implicit {u}"
            );
        }
    }

    // 4. SAMPLE stability and fallback when the sampled value is deleted.
    {
        let s = Store::in_memory(StoreOptions::default());
        upd(
            &s,
            &format!("{PREFIX}INSERT DATA {{ :a :g :g1 ; :v 2 . :b :g :g1 ; :v 1 }}"),
        )
        .unwrap();
        let q = "SELECT ?g (SAMPLE(?v) AS ?sv) WHERE { ?x :g ?g . ?x :v ?v } GROUP BY ?g";
        let mut c = build_with_mode(&s, q, AggregateErrors::Jena);
        let first = result(&c);
        assert_eq!(first.len(), 1);
        // Delete whichever value was sampled; the remaining value must be reported.
        let sampled_is_1 = first[0].contains("\"1\"");
        if sampled_is_1 {
            upd(&s, &format!("{PREFIX}DELETE DATA {{ :b :g :g1 ; :v 1 }}")).unwrap();
        } else {
            upd(&s, &format!("{PREFIX}DELETE DATA {{ :a :g :g1 ; :v 2 }}")).unwrap();
        }
        step(&s, &mut c);
        check_mode(
            &s,
            &c,
            q,
            AggregateErrors::Jena,
            "after deleting sampled value",
        );
    }

    // 5. Unknown Group checkpoint state version is cleanly refused with Error::Unsupported.
    {
        let s = Store::in_memory(StoreOptions::default());
        upd(&s, &format!("{PREFIX}INSERT DATA {{ :a :g :g1 ; :v 1 }}")).unwrap();
        let q = "SELECT ?g (COUNT(?v) AS ?n) WHERE { ?x :g ?g . ?x :v ?v } GROUP BY ?g";
        let c = build_with_mode(&s, q, AggregateErrors::Jena);
        let snap = s.snapshot();
        let mut w = super::persist::Writer::new(&snap, &c.terms);
        w.zset(&c.result).unwrap();
        w.u64(super::ops::group::GROUP_STATE_VERSION + 1);
        let bad_body = w.finish();
        let parsed = sparql::parse_query(&format!("{PREFIX}{XSD}{q}"), None, &[]).unwrap();
        let mut target = Circuit::new(compile(&parsed, None).unwrap(), None);
        let err = target.decode(&bad_body, &snap).unwrap_err();
        assert!(
            matches!(err, sparkles_core::Error::Unsupported(_)),
            "expected Unsupported for unknown group checkpoint version, got {err:?}"
        );
    }
}

/// Deleting many groups reclaims backing allocations in `Group` and its accumulators,
/// `clear_state` drops them on rebuild, and `Group::bytes()` charges actual capacity
/// (including `Vec<AggState>` for `COUNT`).
#[test]
fn view_group_budget_reclaims_backing_allocations_after_deletions() {
    fn find_group(n: &super::ops::Node) -> Option<&super::ops::group::Group> {
        match &n.op {
            super::ops::Op::Group(g) => Some(g),
            _ => n.children().into_iter().find_map(find_group),
        }
    }

    let queries = [
        "SELECT ?g (COUNT(*) AS ?c) WHERE { ?x :g ?g } GROUP BY ?g",
        "SELECT ?g (SUM(?v) AS ?s) (MIN(?v) AS ?lo) (COUNT(DISTINCT ?v) AS ?cd) WHERE { ?x :g ?g ; :v ?v } GROUP BY ?g",
    ];
    for prov in [
        super::prov::Provenance::None,
        super::prov::Provenance::Count,
    ] {
        for q in queries {
            let s = Store::in_memory(StoreOptions::default());
            let parsed = sparql::parse_query(&format!("{PREFIX}{q}"), None, &[]).expect("parse");
            let mut c = Circuit::new(compile(&parsed, None).expect("compile"), None);
            c.set_provenance(prov).expect("set provenance");
            c.build(s.snapshot(), &Control::none()).expect("build");

            let mut ins = String::from(PREFIX);
            ins.push_str("INSERT DATA { ");
            for i in 0..1000 {
                ins.push_str(&format!(":s{i} :g :g{i} ; :v {i} . "));
            }
            ins.push('}');
            upd(&s, &ins).unwrap();
            step(&s, &mut c);
            let group = find_group(&c.root).expect("Group operator");
            let peak_bytes = group.bytes();
            let (peak_slots_alloc, peak_idx_alloc) = group.backing_allocations();
            let peak_gann_alloc = group.gann_allocation_size();
            assert!(peak_slots_alloc > 0 && peak_idx_alloc > 0);
            if !prov.is_none() {
                assert!(
                    peak_gann_alloc >= 1000 * 16,
                    "expected provenance gann backing allocation for 1000 groups, got {peak_gann_alloc}: {q}"
                );
                assert!(
                    peak_bytes >= peak_gann_alloc as u64 + peak_idx_alloc as u64,
                    "group.bytes() ({peak_bytes}) must include full index and gann backing allocations"
                );
            }
            // COUNT stores Vec<AggState> per slot; Group::bytes() must not undercount at 8 B/group.
            assert!(
                peak_bytes >= 1000 * 64,
                "peak_bytes={peak_bytes} too small for 1000 groups ({prov:?}): {q}"
            );

            // Delete 850 groups -> backing buffers (and gann) shrink well below peak.
            let mut del = String::from(PREFIX);
            del.push_str("DELETE DATA { ");
            for i in 0..850 {
                del.push_str(&format!(":s{i} :g :g{i} ; :v {i} . "));
            }
            del.push('}');
            upd(&s, &del).unwrap();
            step(&s, &mut c);
            let group = find_group(&c.root).expect("Group operator");
            let shrunk_bytes = group.bytes();
            let (shrunk_slots_alloc, shrunk_idx_alloc) = group.backing_allocations();
            let shrunk_gann_alloc = group.gann_allocation_size();
            assert!(
                shrunk_bytes < peak_bytes / 2,
                "expected shrunk bytes {shrunk_bytes} < peak/2 ({}) ({prov:?}): {q}",
                peak_bytes / 2
            );
            assert!(shrunk_slots_alloc < peak_slots_alloc && shrunk_idx_alloc < peak_idx_alloc);
            if !prov.is_none() {
                assert!(
                    shrunk_gann_alloc < peak_gann_alloc,
                    "expected gann backing allocation {shrunk_gann_alloc} < peak {peak_gann_alloc}: {q}"
                );
            }
            check(&s, &c, q, "after partial drain");

            // Drain the remaining 150 groups -> 0 bytes and 0 retained backing allocation.
            let mut del2 = String::from(PREFIX);
            del2.push_str("DELETE DATA { ");
            for i in 850..1000 {
                del2.push_str(&format!(":s{i} :g :g{i} ; :v {i} . "));
            }
            del2.push('}');
            upd(&s, &del2).unwrap();
            step(&s, &mut c);
            let group = find_group(&c.root).expect("Group operator");
            assert_eq!(
                group.bytes(),
                0,
                "drained group must report 0 bytes ({prov:?}): {q}"
            );
            assert_eq!(
                group.backing_allocations(),
                (0, 0),
                "drained group must release backing allocations ({prov:?}): {q}"
            );
            assert_eq!(
                group.gann_allocation_size(),
                0,
                "drained group must release gann backing allocation ({prov:?}): {q}"
            );
            check(&s, &c, q, "after full drain");

            // Tombstone-heavy partial drain: 224 groups -> delete 100 (124 live, 256-bucket
            // table kept and fully charged) -> delete 74 more (50 live, backing shrinks).
            if !prov.is_none() {
                let mut ins224 = String::from(PREFIX);
                ins224.push_str("INSERT DATA { ");
                for i in 0..224 {
                    ins224.push_str(&format!(":s{i} :g :g{i} ; :v {i} . "));
                }
                ins224.push('}');
                upd(&s, &ins224).unwrap();
                step(&s, &mut c);
                let g224 = find_group(&c.root).expect("Group operator");
                let alloc224 = g224.gann_allocation_size();
                assert!(alloc224 > 0);

                let mut del100 = String::from(PREFIX);
                del100.push_str("DELETE DATA { ");
                for i in 0..100 {
                    del100.push_str(&format!(":s{i} :g :g{i} ; :v {i} . "));
                }
                del100.push('}');
                upd(&s, &del100).unwrap();
                step(&s, &mut c);
                let g124 = find_group(&c.root).expect("Group operator");
                assert_eq!(g124.gann_allocation_size(), alloc224);
                assert!(
                    g124.bytes() >= alloc224 as u64,
                    "group.bytes() must charge full tombstone-bearing gann allocation"
                );

                let mut del74 = String::from(PREFIX);
                del74.push_str("DELETE DATA { ");
                for i in 100..174 {
                    del74.push_str(&format!(":s{i} :g :g{i} ; :v {i} . "));
                }
                del74.push('}');
                upd(&s, &del74).unwrap();
                step(&s, &mut c);
                let g50 = find_group(&c.root).expect("Group operator");
                assert!(
                    g50.gann_allocation_size() < alloc224,
                    "tombstone-heavy gann must shrink below {alloc224}, got {}",
                    g50.gann_allocation_size()
                );

                let mut del_rest = String::from(PREFIX);
                del_rest.push_str("DELETE DATA { ");
                for i in 174..224 {
                    del_rest.push_str(&format!(":s{i} :g :g{i} ; :v {i} . "));
                }
                del_rest.push('}');
                upd(&s, &del_rest).unwrap();
                step(&s, &mut c);
            }

            // Re-populate and rebuild on an empty store -> clear_state drops allocations too.
            upd(&s, &ins).unwrap();
            step(&s, &mut c);
            assert!(find_group(&c.root).unwrap().bytes() >= 1000 * 64);
            let empty = Store::in_memory(StoreOptions::default());
            c.build(empty.snapshot(), &Control::none()).unwrap();
            let group = find_group(&c.root).expect("Group operator");
            assert_eq!(group.bytes(), 0);
            assert_eq!(group.backing_allocations(), (0, 0));
            assert_eq!(group.gann_allocation_size(), 0);
        }
    }
}

/// `Pass::with_agg_ctx` shares `Circuit::terms` directly without copying historical local
/// keys into a separate vocabulary, and enforces `max_memory_bytes` when an aggregate
/// interns new local terms.
#[test]
fn view_group_agg_ctx_zero_copy_and_memory_limit() {
    let s = Store::in_memory(StoreOptions::default());
    let q = "SELECT (COUNT(*) AS ?n) WHERE { ?s :p ?v BIND(CONCAT(\"payload-\", STR(?v), \"-0123456789abcdef0123456789abcdef0123456789abcdef\") AS ?key) }";
    let mut c = circuit(&s, q);

    // Accumulate many historical local keys in `c.terms`, then delete those rows.
    let mut ins = String::from(PREFIX);
    ins.push_str("INSERT DATA { ");
    for i in 0..200 {
        ins.push_str(&format!(":s{i} :p {i} . "));
    }
    ins.push('}');
    upd(&s, &ins).unwrap();
    step(&s, &mut c);
    let mut del = String::from(PREFIX);
    del.push_str("DELETE DATA { ");
    for i in 0..199 {
        del.push_str(&format!(":s{i} :p {i} . "));
    }
    del.push('}');
    upd(&s, &del).unwrap();
    step(&s, &mut c);
    assert!(c.terms.key_count() >= 200);
    assert!(c.terms.bytes() > 16_384);

    // Directly observe that `Pass::with_agg_ctx` moves `c.terms`'s exact backing into
    // `agg_ctx` with zero copies and zero memory charge for historical keys, and restores
    // the exact same backing on return.
    let ptrs_before = c.terms.backing_ptrs();
    {
        let snap = s.snapshot();
        let vis = super::pass::Vis::new(None, &snap);
        let ctl = Control::none();
        let mut pass = super::pass::Pass::new(
            snap,
            None,
            &[],
            &[],
            &mut c.terms,
            &vis,
            None,
            &ctl,
            &c.vars,
        );
        pass.max_memory_bytes = Some(4096);
        pass.with_agg_ctx(|ctx| {
            assert_eq!(
                ctx.circuit_terms_backing_ptrs(),
                Some(ptrs_before),
                "agg_ctx must borrow Circuit::terms backing directly without copying"
            );
            assert_eq!(
                ctx.mem_peak(),
                0,
                "attaching historical Circuit::terms must charge 0 bytes"
            );
            assert!(
                ctx.value(sparkles_core::id::Id::local(0)).is_some(),
                "historical local term must resolve through moved Terms"
            );
            Ok(())
        })
        .unwrap();
    }
    assert_eq!(
        c.terms.backing_ptrs(),
        ptrs_before,
        "Restore guard must return the exact Circuit::terms backing"
    );

    // Apply a 1-row change with headroom smaller than `c.terms.bytes()` on top of the
    // circuit's already-retained state: copying `c.terms` would exceed the budget.
    let before_bytes = c.bytes();
    assert!(c.terms.bytes() > 8192 * 2);
    c.max_memory_bytes = Some(before_bytes + 8192);
    upd(&s, &format!("{PREFIX}INSERT DATA {{ :s999 :p 999 }}")).unwrap();
    step(&s, &mut c);
    check(&s, &c, q, "1-row change under tight memory budget");

    // When GROUP_CONCAT expands a single distinct string with large multiplicity past
    // `max_memory_bytes`, `Ordered::read` refuses it before allocating past the limit.
    let s2 = Store::in_memory(StoreOptions::default());
    let q2 = "SELECT ?g (GROUP_CONCAT(?v; SEPARATOR=\",\") AS ?gc) WHERE { ?x :g ?g ; :v ?v } GROUP BY ?g";
    let mut c2 = circuit(&s2, q2);
    let mut rep_ins = String::from(PREFIX);
    rep_ins.push_str("INSERT DATA { ");
    for i in 0..500 {
        rep_ins.push_str(&format!(":r{i} :g :g1 ; :v \"0123456789abcdef\" . "));
    }
    rep_ins.push('}');
    upd(&s2, &rep_ins).unwrap();
    c2.max_memory_bytes = Some(2048);
    let d2 = DeltaSet::read(&s2, c2.applied, &Control::none());
    let err = c2
        .advance(&d2, &Control::none())
        .err()
        .expect("expected BudgetExceeded error");
    assert!(
        matches!(err, sparkles_core::Error::BudgetExceeded(_)),
        "expected BudgetExceeded from repeated GROUP_CONCAT, got {err:?}"
    );
}

/// Incremental views handle the decimal-range boundary with floats/doubles, cancellation in
/// `Group::apply`, `MIN`/`MAX` lexical ties across retraction/compaction, and `SAMPLE`
/// stability on single-commit replacements.
#[test]
fn view_group_decimal_boundary_ties_sample_and_cancel() {
    const XSD: &str = "PREFIX xsd: <http://www.w3.org/2001/XMLSchema#> ";

    // 1. Decimal-range boundary with double promotion and demotion back to UNDEF / decimal.
    {
        let s = Store::in_memory(StoreOptions::default());
        let q = "SELECT (SUM(?v) AS ?s) (AVG(?v) AS ?a) WHERE { ?x :v ?v }";
        let mut c = circuit(&s, q);
        upd(
            &s,
            &format!(
                "{PREFIX}{XSD}INSERT DATA {{ :a :v 100000000000000000000.0 . :b :v 100000000000000000000.0 }}"
            ),
        )
        .unwrap();
        step(&s, &mut c);
        check(&s, &c, q, "pure decimal overflow");

        upd(&s, &format!("{PREFIX}{XSD}INSERT DATA {{ :c :v 0.0e0 }}")).unwrap();
        step(&s, &mut c);
        let with_double = result(&c);
        assert_eq!(with_double.len(), 1);
        assert!(
            !with_double[0].contains("UNDEF"),
            "expected finite double SUM and AVG, got {:?}",
            with_double
        );

        // Adding two copies of 2e38f stages float arithmetic before promoting to double,
        // producing double INF while 0.0e0 is present and demoting to float INF when
        // 0.0e0 is retracted.
        upd(
            &s,
            &format!(
                "{PREFIX}{XSD}INSERT DATA {{ :f1 :v \"2.0e38\"^^xsd:float . :f2 :v \"2.0e38\"^^xsd:float }}"
            ),
        )
        .unwrap();
        step(&s, &mut c);
        let with_mixed = result(&c);
        assert_eq!(with_mixed.len(), 1);
        assert!(
            with_mixed[0].contains("\"INF\"^^<http://www.w3.org/2001/XMLSchema#double>"),
            "expected staged float overflow promoted to double INF, got {:?}",
            with_mixed
        );

        upd(&s, &format!("{PREFIX}{XSD}DELETE DATA {{ :c :v 0.0e0 }}")).unwrap();
        step(&s, &mut c);
        let without_double = result(&c);
        assert_eq!(without_double.len(), 1);
        assert!(
            without_double[0].contains("\"INF\"^^<http://www.w3.org/2001/XMLSchema#float>"),
            "retracting 0.0e0 with two 2e38f floats should demote to float INF, got {:?}",
            without_double
        );

        upd(
            &s,
            &format!(
                "{PREFIX}{XSD}DELETE DATA {{ :f1 :v \"2.0e38\"^^xsd:float . :f2 :v \"2.0e38\"^^xsd:float }}"
            ),
        )
        .unwrap();
        step(&s, &mut c);
        check(
            &s,
            &c,
            q,
            "after retracting double and floats back to overflow",
        );

        upd(
            &s,
            &format!("{PREFIX}{XSD}DELETE DATA {{ :b :v 100000000000000000000.0 }}"),
        )
        .unwrap();
        step(&s, &mut c);
        check(&s, &c, q, "after retracting one large decimal");
    }

    // 2. MIN/MAX lexical ties ("01"^^xsd:integer vs "001"^^xsd:integer) across retraction
    //    and compaction, asserting BOTH projected cells.
    {
        let s = Store::in_memory(StoreOptions::default());
        let q =
            "SELECT ?g (MIN(?v) AS ?lo) (MAX(?v) AS ?hi) WHERE { ?x :g ?g ; :v ?v } GROUP BY ?g";
        let mut c = circuit(&s, q);
        assert_eq!(c.columns(), ["g", "lo", "hi"]);
        upd(
            &s,
            &format!("{PREFIX}{XSD}INSERT DATA {{ :a :g :g1 ; :v \"01\"^^xsd:integer }}"),
        )
        .unwrap();
        step(&s, &mut c);
        upd(
            &s,
            &format!("{PREFIX}{XSD}INSERT DATA {{ :b :g :g1 ; :v \"001\"^^xsd:integer }}"),
        )
        .unwrap();
        step(&s, &mut c);
        let expected_tied = vec![
            "<http://ex/g1> \"01\"^^<http://www.w3.org/2001/XMLSchema#integer> \"01\"^^<http://www.w3.org/2001/XMLSchema#integer>"
                .to_string(),
        ];
        assert_eq!(
            result(&c),
            expected_tied,
            "first-seen lexical tie must win for both MIN and MAX before compaction"
        );
        // Compaction keeps the tie-run order for both MIN and MAX.
        s.compact().unwrap();
        step(&s, &mut c);
        assert_eq!(
            result(&c),
            expected_tied,
            "compaction preserves lexical tie order for both MIN and MAX"
        );

        // Retracting "01" switches both MIN and MAX to "001".
        upd(
            &s,
            &format!("{PREFIX}{XSD}DELETE DATA {{ :a :g :g1 ; :v \"01\"^^xsd:integer }}"),
        )
        .unwrap();
        step(&s, &mut c);
        let expected_after = vec![
            "<http://ex/g1> \"001\"^^<http://www.w3.org/2001/XMLSchema#integer> \"001\"^^<http://www.w3.org/2001/XMLSchema#integer>"
                .to_string(),
        ];
        assert_eq!(
            result(&c),
            expected_after,
            "retracting first tie must reveal second for both MIN and MAX"
        );
        check(&s, &c, q, "after retracting lexical tie");
    }

    // 3. SAMPLE stability when a single commit replaces one row holding the sampled value
    //    with another row holding the same value while a smaller value exists in the group.
    {
        let s = Store::in_memory(StoreOptions::default());
        let q = "SELECT ?g (SAMPLE(?v) AS ?sv) WHERE { ?x :g ?g ; :v ?v } GROUP BY ?g";
        let mut c = circuit(&s, q);
        upd(&s, &format!("{PREFIX}INSERT DATA {{ :a :g :g1 ; :v 2 }}")).unwrap();
        step(&s, &mut c);
        let initial = result(&c);
        assert_eq!(initial.len(), 1);
        assert!(initial[0].contains("\"2\""));

        // Add a smaller value: SAMPLE stays 2.
        upd(&s, &format!("{PREFIX}INSERT DATA {{ :b :g :g1 ; :v 1 }}")).unwrap();
        step(&s, &mut c);
        assert_eq!(result(&c), initial, "SAMPLE stays stable on smaller insert");

        // Replace :a (value 2) with :c (value 2) in one commit: SAMPLE must stay 2, not flip to 1.
        upd(
            &s,
            &format!(
                "{PREFIX}DELETE DATA {{ :a :g :g1 ; :v 2 }} ; INSERT DATA {{ :c :g :g1 ; :v 2 }}"
            ),
        )
        .unwrap();
        step(&s, &mut c);
        assert_eq!(
            result(&c),
            initial,
            "SAMPLE stays stable across single-commit replacement"
        );
    }

    // 4. Pre-cancelled Control aborts Group::apply cleanly.
    {
        let s = Store::in_memory(StoreOptions::default());
        let q = "SELECT ?g (COUNT(*) AS ?n) WHERE { ?x :g ?g } GROUP BY ?g";
        let mut c = circuit(&s, q);
        upd(&s, &format!("{PREFIX}INSERT DATA {{ :a :g :g1 }}")).unwrap();
        let d = DeltaSet::read(&s, c.applied, &Control::none());
        let ctl = Control::none();
        ctl.cancel.cancel();
        let err = c.advance(&d, &ctl).err().expect("expected Cancelled error");
        assert!(
            matches!(err, sparkles_core::Error::Cancelled),
            "expected Cancelled, got {err:?}"
        );
    }
}

#[test]
fn standalone_circuit_releases_explicit_parent_credit_and_rolls_back_skipped_commit() {
    use sparkles_core::error::{BudgetKind, Error};
    use sparkles_core::sparql::pool::QueryPool;
    let store = Store::in_memory(Default::default());
    sparkles_core::sparql::update::update(
        &store,
        "INSERT DATA { <urn:s> <urn:p> 1 }",
        &Default::default(),
    )
    .unwrap();
    let query =
        sparkles_core::sparql::parse_query("SELECT ?s WHERE { ?s <urn:p> ?o }", None, &[]).unwrap();
    for include_pool in [false, true] {
        let mut c = Circuit::new(compile(&query, None).unwrap(), None);
        let pool = QueryPool::new(8 << 20);
        let parent = if include_pool {
            pool.work_parent()
        } else {
            let lease = Arc::new(parking_lot::Mutex::new(
                pool.work_parent().reserve(0).unwrap(),
            ));
            let take = lease.clone();
            sparkles_budget::MemoryDomain::unpooled().parent(
                move |bytes| take.lock().try_grow(bytes),
                move |bytes| {
                    let released = lease.lock().split(bytes).unwrap();
                    drop(released);
                },
            )
        };
        c.set_pool(include_pool.then(|| pool.clone()), Some(parent));
        let snap = store.snapshot();
        c.build(snap.clone(), &Control::none()).unwrap();
        let body = c.encode(&snap).unwrap();
        c.decode(&body, &snap).unwrap();
        assert!(c.drain_retired().is_empty());
        c.reset(&DeltaSet::at(snap.clone()), &Control::none())
            .unwrap();
        assert!(c.drain_retired().is_empty());

        upd(
            &store,
            &format!("INSERT DATA {{ <urn:s{include_pool}> <urn:unrelated> 1 }}"),
        )
        .unwrap();
        let next = store.snapshot();
        let delta = DeltaSet::read(&store, snap.commit, &Control::none());
        let filler = pool
            .work_parent()
            .reserve(pool.capacity() - pool.granted())
            .unwrap();
        c.set_local_limit(Some(c.bytes()));
        assert!(matches!(
            c.advance(&delta, &Control::none()),
            Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory
        ));
        assert_eq!(c.applied, snap.commit);
        assert_eq!(c.snap.as_ref().unwrap().commit, snap.commit);
        assert_eq!(c.version.as_ref().unwrap().commit, snap.commit);
        assert!(c.drain_retired().is_empty());
        drop(filler);
        // A bump that clears the version can reach the final local commit check
        // without any new allocation. Its failure must restore the old publication.
        c.keep_result = false;
        c.set_local_limit(Some(1));
        assert!(c.set_applied(next.commit).is_err());
        assert_eq!(c.version.as_ref().unwrap().commit, snap.commit);
        assert_eq!(c.applied, snap.commit);
        c.keep_result = true;
        c.set_local_limit(None);
        c.advance(&delta, &Control::none()).unwrap();
        assert!(c.drain_retired().is_empty());

        let control = Control::none();
        control.cancel.cancel();
        assert!(matches!(
            c.build(next.clone(), &control),
            Err(Error::Cancelled)
        ));
        assert_eq!(pool.granted(), 0);
        c.build(next.clone(), &Control::none()).unwrap();
        assert!(matches!(
            c.reset(&DeltaSet::at(next.clone()), &control),
            Err(Error::Cancelled)
        ));
        assert_eq!(pool.granted(), 0);
        c.build(next.clone(), &Control::none()).unwrap();
        assert!(c.decode(&[], &next).is_err());
        assert_eq!(pool.granted(), 0);
    }
}

/// The graph a dataset's materialized inferences are written to.
const INFERRED: &str = "urn:x-sparkles:inferred";

/// The passes of `c`'s `recompute` nodes whose change was enumerated.
fn enumerated(n: &super::ops::Node) -> u64 {
    let own = match &n.op {
        super::ops::Op::Recompute(r) => r.enumerated,
        _ => 0,
    };
    own + n.children().into_iter().map(enumerated).sum::<u64>()
}

fn inferred_circuit(store: &Store, q: &str, inf: &super::Inference) -> Circuit {
    let parsed = sparql::parse_query(&format!("{PREFIX}{q}"), None, &[]).expect("parse");
    let mut c = Circuit::new(compile(&parsed, Some(inf.reason())).expect("compile"), None);
    c.inference = Some(Arc::new(inf.clone()));
    c.build(store.snapshot(), &Control::none()).expect("build");
    c
}

fn inferred_oracle(store: &Store, q: &str, c: &Circuit, inf: &super::Inference) -> Vec<String> {
    let r = sparql::query(
        store.snapshot(),
        &format!("{PREFIX}{q}"),
        &QueryOptions {
            no_cache: true,
            rdfs: inf.rdfs.clone(),
            default_graph_extra: inf.default_graph_extra.clone(),
            ..Default::default()
        },
    )
    .expect("oracle query");
    let mut out: Vec<String> = match c.kind {
        Kind::Ask => {
            if r.boolean {
                vec!["true".into()]
            } else {
                vec![]
            }
        }
        Kind::Construct => r
            .triples()
            .iter()
            .map(|t| {
                let s = canon(&Some(Term::from(t.subject.clone())));
                let o = canon(&Some(t.object.clone()));
                format!("{s} {} {o}", t.predicate)
            })
            .collect(),
        Kind::Select => {
            let cols = c.columns();
            let idx: Vec<usize> = cols
                .iter()
                .map(|c| r.variables().iter().position(|v| v == c).expect("column"))
                .collect();
            r.test_application_rows()
                .iter()
                .map(|row| {
                    idx.iter()
                        .map(|&i| canon(&row[i]))
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .collect()
        }
    };
    out.sort();
    out
}

/// A view of a basic graph pattern over a dataset's materialized inferences follows each
/// commit from the changed triples of the merged default graph, exactly as the query
/// evaluated again, through triples stated in both graphs, joins across them, blank
/// nodes of the pattern and deletions; a dataset clause and RDFS on read evaluate again.
#[test]
fn materialized_inference_views_enumerate_their_change() {
    let inf = super::Inference::new(None, vec![INFERRED.into()]).expect("inference");
    let queries = [
        "SELECT ?x ?n WHERE { ?x a :Person . ?x :name ?n }",
        "SELECT ?x ?y WHERE { ?x :knows ?y . ?y :knows ?x }",
        "SELECT ?x WHERE { ?x :knows [] }",
        "SELECT * WHERE { ?s ?p ?o }",
        "ASK { ?x :knows ?x }",
        "CONSTRUCT { ?y :knownBy ?x } WHERE { ?x :knows ?y . ?y a :Person }",
        "SELECT ?x WHERE { ?x :knows ?y . ?y :knows ?z . ?z :knows ?x }",
    ];
    let mut rng = StdRng::seed_from_u64(958);
    for q in queries {
        let s = store();
        let mut c = inferred_circuit(&s, q, &inf);
        assert_eq!(result(&c), inferred_oracle(&s, q, &c, &inf), "build: {q}");
        for step_no in 0..60 {
            let mut ops = Vec::new();
            for _ in 0..rng.random_range(1..4) {
                let a = rng.random_range(0..5);
                let b = rng.random_range(0..5);
                let triple = match rng.random_range(0..4) {
                    0 => format!(":n{a} a :Person"),
                    1 => format!(":n{a} :name \"n{b}\""),
                    _ => format!(":n{a} :knows :n{b}"),
                };
                let graph = rng.random_range(0..3);
                let body = if graph == 0 {
                    format!("GRAPH <{INFERRED}> {{ {triple} }}")
                } else {
                    triple
                };
                let op = if rng.random_range(0..3) == 0 {
                    "DELETE"
                } else {
                    "INSERT"
                };
                ops.push(format!("{op} DATA {{ {body} }}"));
            }
            upd(&s, &format!("{PREFIX}{}", ops.join(" ; "))).unwrap();
            step(&s, &mut c);
            assert_eq!(
                result(&c),
                inferred_oracle(&s, q, &c, &inf),
                "step {step_no} of {q}: {ops:?}"
            );
        }
        assert!(enumerated(&c.root) > 0, "{q} enumerates its change");
    }
    // a dataset clause and RDFS on read evaluate the query again
    let rdfs = super::Inference::new(
        Some(Arc::new(sparkles_core::sparql::rdfs::RdfsOnRead::fixed(
            Default::default(),
        ))),
        vec![INFERRED.into()],
    )
    .expect("inference");
    for (q, inf) in [
        ("SELECT ?x WHERE { ?x :knows ?y }", &rdfs),
        ("SELECT ?x FROM <http://ex/g> WHERE { ?x :knows ?y }", &inf),
    ] {
        let s = store();
        let mut c = inferred_circuit(&s, q, inf);
        upd(&s, &format!("{PREFIX} INSERT DATA {{ :n1 :knows :n2 }}")).unwrap();
        step(&s, &mut c);
        assert_eq!(result(&c), inferred_oracle(&s, q, &c, inf), "{q}");
        assert_eq!(enumerated(&c.root), 0, "{q} evaluates again");
    }
}

/// A view that calls a property function over a dataset's materialized inferences is
/// evaluated again: `list:member` reads every cell of the list, which its pattern does
/// not name, so a change of a later cell changes the view.
#[test]
fn materialized_inference_views_with_property_functions_evaluate_again() {
    let inf = super::Inference::new(None, vec![INFERRED.into()]).expect("inference");
    let s = store();
    upd(
        &s,
        &format!(
            "{PREFIX} PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
             INSERT DATA {{ :head rdf:first :x ; rdf:rest :cell2 .
                           :cell2 rdf:first :y ; rdf:rest rdf:nil }}"
        ),
    )
    .unwrap();
    let q = "SELECT ?v WHERE { :head <http://jena.apache.org/ARQ/list#member> ?v }";
    let mut c = inferred_circuit(&s, q, &inf);
    assert_eq!(result(&c), inferred_oracle(&s, q, &c, &inf), "build");
    assert_eq!(result(&c).len(), 2);
    for u in [
        "DELETE DATA { :cell2 rdf:first :y } ; INSERT DATA { :cell2 rdf:first :z }",
        "INSERT DATA { GRAPH <urn:x-sparkles:inferred> { :cell2 rdf:first :w } }",
        "DELETE DATA { :cell2 rdf:first :z }",
    ] {
        upd(
            &s,
            &format!("{PREFIX} PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> {u}"),
        )
        .unwrap();
        step(&s, &mut c);
        assert_eq!(result(&c), inferred_oracle(&s, q, &c, &inf), "after {u}");
    }
    assert_eq!(enumerated(&c.root), 0, "the view evaluates again");
}

/// Set the join work bound of every enumerable node of `n`.
fn bound_join_work(n: &mut super::ops::Node, w: u64) {
    if let super::ops::Op::Recompute(r) = &mut n.op {
        r.set_max_join_work(w);
    }
    for c in n.children_mut() {
        bound_join_work(c, w);
    }
}

/// One inserted triple that joins with many stored ones: the enumeration stops at its
/// work bound or the circuit's memory bound before it holds the join, and the pass
/// evaluates the view again or refuses cleanly.
#[test]
fn materialized_inference_views_bound_their_join_fan_out() {
    let inf = super::Inference::new(None, vec![INFERRED.into()]).expect("inference");
    let fan_out = 3000;
    let seed = |s: &Store| {
        let mut body = String::new();
        for i in 0..fan_out {
            body.push_str(&format!(":hub :q :z{i} . "));
        }
        upd(s, &format!("{PREFIX} INSERT DATA {{ {body} }}")).unwrap();
    };
    let q = "SELECT ?x WHERE { ?x :p ?y . ?y :q ?z }";

    // under the work bound the change is enumerated
    let s = store();
    seed(&s);
    let mut c = inferred_circuit(&s, q, &inf);
    upd(&s, &format!("{PREFIX} INSERT DATA {{ :a :p :hub }}")).unwrap();
    step(&s, &mut c);
    assert_eq!(result(&c), inferred_oracle(&s, q, &c, &inf));
    assert_eq!(enumerated(&c.root), 1);

    // past the work bound the view is evaluated again, with the same result
    let s = store();
    seed(&s);
    let mut c = inferred_circuit(&s, q, &inf);
    bound_join_work(&mut c.root, 100);
    upd(&s, &format!("{PREFIX} INSERT DATA {{ :a :p :hub }}")).unwrap();
    step(&s, &mut c);
    assert_eq!(result(&c), inferred_oracle(&s, q, &c, &inf));
    assert_eq!(enumerated(&c.root), 0, "the join passed its work bound");

    // past the circuit's memory bound the enumeration gives way before it holds the
    // join's triples, and the evaluation it falls back to fits or refuses cleanly
    let s = store();
    seed(&s);
    let mut c = inferred_circuit(&s, q, &inf);
    c.max_memory_bytes = Some(64 << 10);
    upd(&s, &format!("{PREFIX} INSERT DATA {{ :a :p :hub }}")).unwrap();
    let d = DeltaSet::read(&s, c.applied, &Control::none());
    match c.advance(&d, &Control::none()) {
        Ok(a) => {
            assert!(!matches!(a, Advance::Reset(_)));
            assert_eq!(result(&c), inferred_oracle(&s, q, &c, &inf));
        }
        Err(e) => assert!(
            matches!(e, sparkles_core::error::Error::BudgetExceeded(_)),
            "{e}"
        ),
    }
    assert_eq!(enumerated(&c.root), 0, "the join passed the memory bound");
}

/// A view over a dataset's materialized inferences whose pattern names a computed
/// GeoSPARQL predicate is evaluated again: the query engine computes the topological
/// relations and `geo:hasMetricLength` from the geometries when the dataset rewrites
/// GeoSPARQL properties, so the stored triples' change is not the view's. `spatial:equals`,
/// which the engine always computes, is refused when the view compiles.
#[test]
fn materialized_inference_views_with_computed_geo_predicates_evaluate_again() {
    let inf = super::Inference::new(None, vec![INFERRED.into()]).expect("inference");
    let spatial = sparql::parse_query(
        &format!("{PREFIX}SELECT ?y WHERE {{ :A <http://jena.apache.org/spatial#equals> ?y }}"),
        None,
        &[],
    )
    .expect("parse");
    assert!(compile(&spatial, Some(inf.reason())).is_err());
    for (q, u) in [
        (
            "SELECT ?y WHERE { :A <http://www.opengis.net/ont/geosparql#sfEquals> ?y }",
            "INSERT DATA { :A <http://www.opengis.net/ont/geosparql#sfEquals> :B }",
        ),
        (
            "SELECT ?len WHERE { :A <http://www.opengis.net/ont/geosparql#hasMetricLength> ?len }",
            "INSERT DATA { :A <http://www.opengis.net/ont/geosparql#hasMetricLength> 4.0 }",
        ),
    ] {
        let s = store();
        let mut c = inferred_circuit(&s, q, &inf);
        assert_eq!(result(&c), inferred_oracle(&s, q, &c, &inf), "build {q}");
        upd(&s, &format!("{PREFIX} {u}")).unwrap();
        step(&s, &mut c);
        assert_eq!(result(&c), inferred_oracle(&s, q, &c, &inf), "after {u}");
        assert_eq!(enumerated(&c.root), 0, "{q} evaluates again");
    }
}

/// The rows a join's scan examines count toward its work bound whether or not they are in
/// the merged default graph: one inserted triple whose join reads many rows of an
/// unrelated named graph passes the bound, and the view is evaluated again.
#[test]
fn materialized_inference_views_count_rows_of_other_graphs() {
    let inf = super::Inference::new(None, vec![INFERRED.into()]).expect("inference");
    let s = store();
    let mut body = String::new();
    for i in 0..3000 {
        body.push_str(&format!(":hub :q :z{i} . "));
    }
    upd(
        &s,
        &format!("{PREFIX} INSERT DATA {{ GRAPH <urn:x-test:other> {{ {body} }} }}"),
    )
    .unwrap();
    let q = "SELECT ?x WHERE { ?x :p ?y . ?y :q ?z }";
    let mut c = inferred_circuit(&s, q, &inf);
    bound_join_work(&mut c.root, 100);
    upd(&s, &format!("{PREFIX} INSERT DATA {{ :a :p :hub }}")).unwrap();
    step(&s, &mut c);
    assert_eq!(result(&c), inferred_oracle(&s, q, &c, &inf));
    assert!(result(&c).is_empty());
    assert_eq!(
        enumerated(&c.root),
        0,
        "the scan examined past the work bound"
    );
}

/// A view over a dataset's materialized inferences whose pattern names a metric property
/// the dataset rewrites reads the geometries' `geo:asWKT` literals, which the pattern does
/// not name. An edit of the geometry alone reaches the view, which evaluates again and
/// reports the new metric length.
#[test]
fn materialized_inference_views_follow_geometry_edits_of_computed_geo_predicates() {
    let inf = super::Inference::new(None, vec![INFERRED.into()]).expect("inference");
    let s = Store::in_memory(StoreOptions::default());
    upd(
        &s,
        "PREFIX : <http://ex/> PREFIX geo: <http://www.opengis.net/ont/geosparql#> \
         INSERT DATA { :g geo:asWKT \"LINESTRING(0 0, 0 1)\"^^geo:wktLiteral }",
    )
    .unwrap();
    s.enable_geo(sparkles_core::geo::GeoConfig {
        query_rewrite: true,
        ..sparkles_core::geo::GeoConfig::default()
    })
    .expect("enable geo");
    s.wait_geo();
    let q = "SELECT ?len WHERE { :g <http://www.opengis.net/ont/geosparql#hasMetricLength> ?len }";
    let mut c = inferred_circuit(&s, q, &inf);
    let before = result(&c);
    assert_eq!(before, inferred_oracle(&s, q, &c, &inf), "build");
    assert_eq!(before.len(), 1, "the dataset computes the metric length");
    upd(
        &s,
        "PREFIX : <http://ex/> PREFIX geo: <http://www.opengis.net/ont/geosparql#> \
         DELETE { :g geo:asWKT ?w } INSERT { :g geo:asWKT \"LINESTRING(0 0, 0 2)\"^^geo:wktLiteral } \
         WHERE { :g geo:asWKT ?w }",
    )
    .unwrap();
    s.wait_geo();
    step(&s, &mut c);
    let after = result(&c);
    assert_eq!(
        after,
        inferred_oracle(&s, q, &c, &inf),
        "after the geometry edit"
    );
    assert_eq!(after.len(), 1);
    assert_ne!(after, before, "the view follows the geometry's new length");
    assert_eq!(enumerated(&c.root), 0, "{q} evaluates again");
}

/// A wide BGP with a non-matching changed triple must not eagerly allocate or charge its
/// traversal `rest` vector, and must poll cancellation/controls during pivot enumeration.
#[test]
fn materialized_inference_views_lazy_traversal_and_control_polling_on_wide_bgp() {
    let inf = super::Inference::new(None, vec![INFERRED.into()]).expect("inference");
    let width = 256usize;
    let s = store();
    // Intern all 256 predicates so `Bgp::resolve` resolves them instead of short-circuiting
    // on `RPat::never`, exercising the full pivot enumeration loop.
    let mut seed = String::new();
    for i in 0..width {
        seed.push_str(&format!(":seed :p{i} :seed . "));
    }
    upd(&s, &format!("{PREFIX} INSERT DATA {{ {seed} }}")).unwrap();

    // Repeated-variable patterns `?x :p{i} ?x` have 1 variable slot (`b_bytes = 8`) and
    // `width - 1` remaining patterns (`rest_bytes = 255 * 8 = 2040`), while a triple
    // `:u :p0 :v` with `:u != :v` passes the outer data footprint check and enters
    // `delta_merged_bounded` without matching any pivot binding.
    let mut body = String::new();
    for i in 0..width {
        body.push_str(&format!("?x :p{i} ?x . "));
    }
    let q = format!("SELECT ?x WHERE {{ {body} }}");
    let mut c = inferred_circuit(&s, &q, &inf);
    assert_eq!(result(&c), inferred_oracle(&s, &q, &c, &inf));

    // Give 512 bytes of scratch headroom above current circuit state: strictly smaller than
    // `rest_bytes` (2040 bytes), so eager `rest` allocation would fail the scratch budget,
    // while lazy allocation succeeds for a non-matching changed triple.
    c.max_memory_bytes = Some(c.bytes() + 512);
    upd(&s, &format!("{PREFIX} INSERT DATA {{ :u :p0 :v }}")).unwrap();
    step(&s, &mut c);
    assert_eq!(result(&c), inferred_oracle(&s, &q, &c, &inf));
    assert_eq!(
        enumerated(&c.root),
        1,
        "non-matching changed triple must enumerate lazily without allocating `rest` scratch"
    );

    // A matching triple triggers lazy `rest` allocation (2040 bytes > 512 headroom) and
    // cleanly falls back to re-evaluation without panicking.
    upd(&s, &format!("{PREFIX} INSERT DATA {{ :other :p0 :other }}")).unwrap();
    let d_match = DeltaSet::read(&s, c.applied, &Control::none());
    match c.advance(&d_match, &Control::none()) {
        Ok(a) => {
            assert!(!matches!(a, Advance::Reset(_)));
            assert_eq!(result(&c), inferred_oracle(&s, &q, &c, &inf));
        }
        Err(e) => assert!(
            matches!(e, sparkles_core::error::Error::BudgetExceeded(_)),
            "expected BudgetExceeded on tight fallback, got {e:?}"
        ),
    }
    assert_eq!(
        enumerated(&c.root),
        1,
        "matching triple whose traversal scratch exceeds budget must fall back"
    );

    // A cancelled control must stop pivot enumeration promptly with `Error::Cancelled`.
    c.max_memory_bytes = None;
    upd(&s, &format!("{PREFIX} INSERT DATA {{ :u2 :p0 :v2 }}")).unwrap();
    let d = DeltaSet::read(&s, c.applied, &Control::none());
    let ctl = Control::none();
    ctl.cancel.cancel();
    let err = match c.advance(&d, &ctl) {
        Err(e) => e,
        Ok(_) => panic!("cancelled control must stop pivot enumeration"),
    };
    assert!(
        matches!(err, sparkles_core::error::Error::Cancelled),
        "expected Cancelled, got {err:?}"
    );
}

#[test]
fn count_bgp_build_and_delta_agree_with_the_fresh_bag() {
    for q in [
        "SELECT ?v WHERE { [] :p ?v }",
        "SELECT ?v WHERE { ?s :p ?v . ?s :p ?w }",
        "SELECT ?v WHERE { GRAPH ?g { ?g :p ?v } }",
        "SELECT * WHERE {}",
    ] {
        let store = Store::in_memory(StoreOptions::default());
        upd(&store,&format!("{PREFIX} INSERT DATA {{ :a :p 1, 2 . :b :p 2 . GRAPH :g {{ :g :p 2 . :other :p 1 }} }}")).unwrap();
        let parsed = sparql::parse_query(&format!("{PREFIX}{q}"), None, &[]).unwrap();
        let mut c = Circuit::new(compile(&parsed, None).unwrap(), None);
        c.set_provenance(super::prov::Provenance::Count).unwrap();
        c.build(store.snapshot(), &Control::none()).unwrap();
        for edit in [
            "",
            "DELETE DATA { :a :p 1 . GRAPH :g { :g :p 2 } }; INSERT DATA { :b :p 3 . GRAPH :g { :g :p 3 } }",
        ] {
            if !edit.is_empty() {
                upd(&store, &format!("{PREFIX}{edit}")).unwrap();
                step(&store, &mut c);
            }
            check(&store, &c, q, edit);
            for (row, w) in c.result.iter() {
                assert_eq!(c.annotation(row).unwrap().count, w, "{q} after {edit}");
            }
        }
    }
}

#[test]
fn merged_default_bgp_is_stateless_across_graph_moves() {
    let s = store();
    let inf = super::Inference::new(None, vec![INFERRED.into(), "urn:extra".into()]).unwrap();
    let q = "SELECT ?x WHERE { ?x :knows ?y . ?y :age ?age }";
    let parsed = sparql::parse_query(&format!("{PREFIX}{q}"), None, &[]).unwrap();
    let mut c = Circuit::new(compile(&parsed, Some(inf.reason())).unwrap(), None);
    c.inferred_query = Some(Arc::new(parsed));
    c.inference = Some(Arc::new(inf.clone()));
    c.build(s.snapshot(), &Control::none()).unwrap();
    assert!(c.merged_bgp && c.root.is_stateless());
    for edit in [
        "INSERT DATA { GRAPH <urn:extra> { :a :knows :b, :c . :d :age 4 } GRAPH <urn:x-sparkles:inferred> { :a :knows :d . :c :age 50 } }",
        "DELETE DATA { :a :knows :b . :c :age 50 }",
        "DELETE DATA { GRAPH <urn:extra> { :a :knows :c } } ; INSERT DATA { GRAPH <urn:x-sparkles:inferred> { :a :knows :c } }",
        "DELETE DATA { GRAPH <urn:extra> { :d :age 4 } }",
        "INSERT DATA { GRAPH <urn:unrelated> { :a :knows :a } }",
    ] {
        upd(&s, &format!("{PREFIX}{edit}")).unwrap();
        step(&s, &mut c);
        assert_eq!(result(&c), inferred_oracle(&s, q, &c, &inf), "{edit}");
    }
}

#[test]
fn resumed_projected_bgp_nets_copies_without_mutating_the_cell() {
    let s = store();
    let start = s.snapshot().commit;
    upd(&s, &format!("{PREFIX}DELETE DATA {{ :b :age 40 }} ; INSERT DATA {{ :d :age 40 . :f :age 30 . :g :age 30 }}")).unwrap();
    let c = circuit(&s, "SELECT ?age WHERE { ?x :age ?age }");
    let before = result(&c);
    let d = DeltaSet::read(&s, start, &Control::none());
    let (delta, _lease) = c.resume_bgp(&d, &Control::none()).unwrap();
    assert_eq!(delta.len(), 1);
    assert_eq!(delta[0].1, 2);
    assert_eq!(result(&c), before);
}

fn o4_merged(s: &Store, graph: &str) -> Circuit {
    let inf = super::Inference::new(None, vec![graph.into()]).unwrap();
    let parsed = sparql::parse_query(
        &format!("{PREFIX}SELECT ?x WHERE {{ ?x :age ?age }}"),
        None,
        &[],
    )
    .unwrap();
    let mut c = Circuit::new(compile(&parsed, Some(inf.reason())).unwrap(), None);
    c.inferred_query = Some(Arc::new(parsed));
    c.inference = Some(Arc::new(inf));
    c.build(s.snapshot(), &Control::none()).unwrap();
    assert!(c.merged_bgp);
    c
}

#[test]
fn o4_default_alias_ignores_named_graph_with_that_iri() {
    let s = store();
    let alias = sparql::ctx::DEFAULT_GRAPH_IRI;
    let mut c = o4_merged(&s, alias);
    let before = result(&c);
    // Write the physical named graph directly, bypassing SPARQL alias handling.
    let mut tx = s.write();
    let q = ["urn:other", "http://ex/age", "urn:object", alias].map(|iri| {
        tx.intern(&Term::NamedNode(oxrdf::NamedNode::new_unchecked(iri)))
            .unwrap()
    });
    tx.insert(q).unwrap();
    tx.commit().unwrap();
    step(&s, &mut c);
    assert_eq!(result(&c), before);
    upd(&s, &format!("{PREFIX}INSERT DATA {{ :new :age 42 }}")).unwrap();
    step(&s, &mut c);
    assert_eq!(result(&c), result(&o4_merged(&s, alias)));
}

#[test]
fn o4_replay_charges_long_literal_and_iri_probes() {
    let s = store();
    let start = s.snapshot().commit;
    upd(&s, &format!("{PREFIX}INSERT DATA {{ :new :age 42 }}")).unwrap();
    let d = DeltaSet::read(&s, start, &Control::none());
    let long = "x".repeat(128 << 10);
    for q in [
        format!("SELECT ?s WHERE {{ ?s :age \"{long}\" }}"),
        format!("SELECT ?s WHERE {{ ?s <urn:{long}> ?v }}"),
    ] {
        let mut c = circuit(&s, &q);
        assert!(c.resume_bgp(&d, &Control::none()).is_some());
        c.set_local_limit(Some(c.bytes() + 8192));
        let before = c.budget_handle().remaining_local();
        assert!(c.resume_bgp(&d, &Control::none()).is_none());
        assert_eq!(c.budget_handle().remaining_local(), before);
    }
}

#[test]
fn o4_merged_graph_charges_long_iri_probe() {
    let s = store();
    let mut c = o4_merged(&s, &format!("urn:{}", "x".repeat(128 << 10)));
    // The insertion resolves a new footprint. The deletion reuses it,
    // so the graph probe in the pass must enforce the limit on its own.
    for op in ["INSERT", "DELETE"] {
        upd(&s, &format!("{PREFIX}{op} DATA {{ :new :age 42 }}")).unwrap();
        let d = DeltaSet::read(&s, c.applied, &Control::none());
        c.set_local_limit(Some(c.bytes() + 8192));
        let before = c.budget_handle().remaining_local();
        assert!(matches!(
            c.advance(&d, &Control::none()),
            Err(sparkles_core::Error::BudgetExceeded(_))
        ));
        assert_eq!(c.budget_handle().remaining_local(), before);
        c.set_local_limit(None);
        step(&s, &mut c);
    }
}

#[test]
fn o4_r2_union_retry_after_right_probe_refusal_matches_fresh() {
    let s = store();
    let q = format!(
        "SELECT ?s WHERE {{ {{ SELECT DISTINCT ?s WHERE {{ ?s :age ?v }} }}
         UNION {{ ?s <urn:{}> ?v }} }}",
        "x".repeat(128 << 10),
    );
    let mut c = circuit(&s, &q);
    assert!(!c.root.has_recompute());
    let old_snap = s.snapshot();
    let before = result(&c);
    let applied = c.applied;
    let published = c.version.clone().unwrap();
    upd(&s, &format!("{PREFIX}INSERT DATA {{ :new :age 42 }}")).unwrap();
    let delta = DeltaSet::read(&s, applied, &Control::none());
    assert!(delta.complete);
    // DISTINCT can apply the insertion before the right probe needs 128 KiB.
    c.set_local_limit(Some(c.bytes() + (32 << 10)));
    assert!(matches!(
        c.advance(&delta, &Control::none()),
        Err(sparkles_core::Error::BudgetExceeded(b)) if b.kind == sparkles_core::BudgetKind::Memory
    ));
    assert_eq!(c.applied, applied);
    assert!(Arc::ptr_eq(&published, c.version.as_ref().unwrap()));
    assert_eq!(result(&c), before);
    // A partially advanced circuit must refuse checkpointing until it rebuilds.
    assert!(matches!(
        c.encode(&old_snap),
        Err(sparkles_core::Error::Corrupt(_))
    ));

    c.set_local_limit(None);
    let retry = c.advance(&delta, &Control::none()).unwrap();
    assert_eq!(result(&c), result(&circuit(&s, &q)));
    assert!(matches!(retry, Advance::Reset(diff) if diff.len() == 1 && diff[0].1 == 1));
    assert_eq!(c.applied, s.snapshot().commit);
    // Once rebuilt, checkpointing succeeds again.
    let encoded = c.encode(&s.snapshot()).expect("encode after rebuild");
    assert!(!encoded.is_empty());
    // The retried left branch must also have exactly one copy to retract.
    upd(&s, &format!("{PREFIX}DELETE DATA {{ :new :age 42 }}")).unwrap();
    step(&s, &mut c);
    assert_eq!(result(&c), before);
}

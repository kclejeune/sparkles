//! Join ordering on cost summaries against the exhaustive program over plan trees:
//! random stars, chains, cycles, snowflakes and other connected groups of 2 to 16
//! patterns, with and without filters, over a random store. Both give the same
//! solutions. Up to ten patterns, the plan on summaries costs no more than the
//! exhaustive program's, and from 13 patterns on, no more than the greedy plan the
//! planner made before. Building the plan checks that every summary matches its plan's
//! cost and rows exactly.

use super::indexjoin::FORCE_INDEX_JOIN;
use super::plan::{Node, REFERENCE_JOIN_ORDER};
use super::*;
use crate::io::{RdfFormat, Source};
use crate::store::{Store, StoreOptions};

const PREFIXES: &str = "PREFIX ex: <http://ex.org/> ";

fn xorshift(mut x: u64) -> impl FnMut() -> u64 {
    move || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    }
}

/// Subjects `ex:s0…` of classes `ex:C0…ex:C3` with mostly one value of each of
/// `ex:p0…ex:p5`: objects `ex:o0…`, integers or strings for `ex:p0…ex:p2`, other
/// subjects for `ex:p3` and `ex:p4`, integers for `ex:p5`.
fn random_ttl(seed: u64, n: usize) -> String {
    let mut next = xorshift(seed);
    let mut t = String::from("@prefix ex: <http://ex.org/> .\n");
    for i in 0..n {
        t.push_str(&format!("ex:s{i} a ex:C{} .\n", next() % 4));
        for p in 0..6 {
            let count = match next() % 10 {
                0 | 1 => 0,
                9 => 2,
                _ => 1,
            };
            for _ in 0..count {
                let o = match (p, next() % 3) {
                    (3 | 4, _) => format!("ex:s{}", next() % n as u64),
                    (5, _) | (_, 0) => format!("{}", next() % 10),
                    (_, 1) => format!("ex:o{}", next() % 6),
                    _ => format!("\"v{}\"", next() % 5),
                };
                t.push_str(&format!("ex:s{i} ex:p{p} {o} .\n"));
            }
        }
    }
    t
}

/// A random connected group of `n` patterns of the given shape, with a filter now and
/// then.
fn random_group(next: &mut impl FnMut() -> u64, shape: u64, n: usize) -> String {
    let mut pats: Vec<String> = Vec::new();
    let link = |next: &mut dyn FnMut() -> u64| format!("ex:p{}", 3 + next() % 2);
    let value = |next: &mut dyn FnMut() -> u64, i: usize| match next() % 8 {
        0 => format!("ex:o{}", next() % 6),
        _ => format!("?o{i}"),
    };
    let mut vars = 1;
    match shape {
        // a star on one subject
        0 => {
            pats.push(format!("?v0 a ex:C{}", next() % 4));
            for i in 1..n {
                pats.push(format!("?v0 ex:p{} {}", next() % 6, value(next, i)));
            }
        }
        // a chain, or a cycle when it closes on its start
        1 | 2 => {
            for i in 0..n {
                let to = if shape == 2 && i == n - 1 { 0 } else { i + 1 };
                pats.push(format!("?v{i} {} ?v{to}", link(next)));
            }
            vars = n + 1;
        }
        // a snowflake: a chain whose nodes have a few values each
        3 => {
            let mut i = 0;
            while pats.len() < n {
                if next().is_multiple_of(3) && vars > 1 {
                    let v = next() as usize % vars;
                    pats.push(format!("?v{v} ex:p{} {}", next() % 3, value(next, i)));
                } else {
                    pats.push(format!("?v{} {} ?v{vars}", vars - 1, link(next)));
                    vars += 1;
                }
                i += 1;
            }
        }
        // anything connected
        _ => {
            for i in 0..n {
                let s = format!("?v{}", next() as usize % vars);
                let (p, o) = if next().is_multiple_of(2) {
                    let o = if next().is_multiple_of(4) && vars > 2 {
                        format!("?v{}", next() as usize % vars)
                    } else {
                        vars += 1;
                        format!("?v{}", vars - 1)
                    };
                    (link(next), o)
                } else {
                    (format!("ex:p{}", next() % 6), value(next, i))
                };
                if next().is_multiple_of(3) && o.starts_with("?v") {
                    pats.push(format!("{o} {p} {s}"));
                } else {
                    pats.push(format!("{s} {p} {o}"));
                }
            }
        }
    }
    let mut q = format!("SELECT * WHERE {{ {} .", pats.join(" . "));
    match next() % 5 {
        0 => q.push_str(&format!(" FILTER(?v0 != ex:s{})", next() % 50)),
        1 if vars > 1 => q.push_str(&format!(" FILTER(?v0 != ?v{})", vars - 1)),
        2 => q.push_str(" FILTER(STRLEN(STR(?v0)) > 4)"),
        _ => {}
    }
    q.push_str(" }");
    q
}

/// `f` with connected groups planned by the reference join ordering, the exhaustive
/// program over plan trees up to 12 patterns and the greedy ordering beyond.
fn reference<T>(f: impl FnOnce() -> T) -> T {
    REFERENCE_JOIN_ORDER.with(|r| r.set(true));
    let out = f();
    REFERENCE_JOIN_ORDER.with(|r| r.set(false));
    out
}

/// The plan of `q`.
fn plan(snap: &Arc<Snapshot>, q: &str, opt: Optimizations) -> Node {
    let text = format!("{PREFIXES}{q}");
    let parsed = parse_query(&text, None, &[]).unwrap_or_else(|e| panic!("{q}: {e}"));
    let (pattern, dataset, base) = split(&parsed);
    let opts = QueryOptions {
        optimizations: Some(opt),
        no_cache: true,
        ..Default::default()
    };
    let ctx = make_ctx(snap.clone(), &opts, dataset, base).unwrap();
    Planner::new(&ctx)
        .plan(pattern, &ActiveGraph::Default, Vec::new())
        .unwrap_or_else(|e| panic!("{q}: {e}"))
}

/// The solutions of `q`, sorted.
fn answer(snap: &Arc<Snapshot>, q: &str, opt: Optimizations) -> Vec<String> {
    let opts = QueryOptions {
        optimizations: Some(opt),
        no_cache: true,
        ..Default::default()
    };
    let r = query(snap.clone(), &format!("{PREFIXES}{q}"), &opts)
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

fn store(seed: u64, n: usize) -> Arc<Snapshot> {
    let s = Store::in_memory(StoreOptions::default());
    s.load(&[Source::from_bytes(
        random_ttl(seed, n).into_bytes(),
        RdfFormat::Turtle,
        None,
    )])
    .unwrap();
    s.snapshot()
}

/// Check one group: the same solutions both ways, and the cost the sizes promise. The
/// exhaustive program is slow on dense groups of more than nine patterns in a debug
/// build, so those are only planned and run on summaries.
fn check(snap: &Arc<Snapshot>, q: &str, n: usize, dense: bool, opt: Optimizations) {
    if dense && (10..=12).contains(&n) {
        plan(snap, q, opt);
        answer(snap, q, opt);
        return;
    }
    let (new, old) = (plan(snap, q, opt), reference(|| plan(snap, q, opt)));
    if n <= 10 || n >= 13 {
        assert!(
            new.cost <= old.cost * (1.0 + 1e-12),
            "{n} patterns cost {} instead of {}: {q}",
            new.cost,
            old.cost
        );
    }
    assert_eq!(
        answer(snap, q, opt),
        reference(|| answer(snap, q, opt)),
        "{q}"
    );
}

#[test]
fn ordering_on_summaries_matches_the_exhaustive_program() {
    let snap = store(0x9e37_79b9_7f4a_7c15, 150);
    let mut next = xorshift(0x2545_f491_4f6c_dd1d);
    for round in 0..120 {
        let n = 2 + round % 15;
        let shape = round as u64 % 5;
        let q = random_group(&mut next, shape, n);
        check(&snap, &q, n, shape.is_multiple_of(4), Optimizations::ALL);
    }
}

/// Index joins off, and forced wherever they apply: the summaries follow the costs
/// either way.
#[test]
fn ordering_on_summaries_with_index_joins_off_and_forced() {
    let snap = store(0x5851_f42d_4c95_7f2d, 120);
    let mut next = xorshift(0x1405_7b7e_f767_814f);
    let no_index = Optimizations::ALL.disable("batched_join").unwrap();
    for round in 0..40 {
        let n = 2 + round % 11;
        let shape = round as u64 % 5;
        let q = random_group(&mut next, shape, n);
        check(&snap, &q, n, shape.is_multiple_of(4), no_index);
        // forced index joins cost their input and one more row, so many plans tie on
        // cost and differ in rows: only the solutions are compared
        FORCE_INDEX_JOIN.with(|f| f.set(true));
        if !shape.is_multiple_of(4) || n < 10 {
            assert_eq!(
                answer(&snap, &q, Optimizations::ALL),
                reference(|| answer(&snap, &q, Optimizations::ALL)),
                "{q}"
            );
        }
        FORCE_INDEX_JOIN.with(|f| f.set(false));
    }
}

/// Stars, where every subset of the patterns is connected, cost no more than the
/// exhaustive program's plans.
#[test]
fn stars_cost_no_more() {
    let snap = store(0x94d0_49bb_1331_11eb, 200);
    let mut next = xorshift(0xbf58_476d_1ce4_e5b9);
    for n in 2..=9 {
        for _ in 0..2 {
            let q = random_group(&mut next, 0, n);
            check(&snap, &q, n, true, Optimizations::ALL);
        }
    }
}

/// Hundreds of patterns plan in bounded time: greedily, with every join costed once
/// per pair of plans.
#[test]
fn large_groups_plan_quickly() {
    let snap = store(0xd6e8_feb8_6659_fd93, 100);
    let mut next = xorshift(0x9e37_79b9_7f4a_7c15);
    for (shape, n) in [(0, 200), (4, 400), (3, 60)] {
        let q = random_group(&mut next, shape, n);
        let t = Instant::now();
        plan(&snap, &q, Optimizations::ALL);
        let took = t.elapsed();
        assert!(
            took < Duration::from_secs(20),
            "{n} patterns took {took:?} to plan"
        );
    }
}

/// A group whose inputs share more than the 128 variables the program tracks keeps the
/// greedy plan, and answers as the reference ordering does.
#[test]
fn groups_sharing_more_than_128_variables_plan_greedily() {
    let snap = store(0x2545_f491_4f6c_dd1d, 40);
    let vars: Vec<String> = (0..130).map(|i| format!("?w{i}")).collect();
    let row = |k: usize| {
        let vals: Vec<String> = (0..130).map(|i| format!("{}", (i + k) % 7)).collect();
        format!("({})", vals.join(" "))
    };
    let values = |rows: &[usize]| {
        format!(
            "{{ VALUES ({}) {{ {} }} }}",
            vars.join(" "),
            rows.iter().map(|&k| row(k)).collect::<Vec<_>>().join(" ")
        )
    };
    let q = format!(
        "SELECT * WHERE {{ {} {} ?s ex:p5 ?w0 . ?s a ?c }}",
        values(&[0, 1, 2]),
        values(&[1, 2, 3])
    );
    let got = answer(&snap, &q, Optimizations::ALL);
    assert!(!got.is_empty(), "{q}");
    assert_eq!(got, reference(|| answer(&snap, &q, Optimizations::ALL)));
}

#[test]
fn path_bridges_and_bounded_sources_avoid_unrelated_products() {
    use super::opt_tests::{has_desc, has_op, load, solutions};
    use std::fmt::Write;
    let store = Store::in_memory(StoreOptions::default());
    let mut data = String::from(
        "@prefix ex: <http://ex.org/> .
        ex:src ex:knows ex:a, ex:b, ex:src .
        ex:a ex:knows ex:b, ex:c .
        ex:b ex:knows ex:c, ex:a .
        ex:c ex:knows ex:src, ex:c ; ex:city ex:x .
        ex:x ex:country ex:y . ex:y ex:name 'here' .
        ex:t ex:name 'tag' . ex:article ex:creator ex:c ; ex:tag ex:t .
        ex:m0 ex:reply ex:m1 . ex:m1 ex:reply ex:m0 .
        ex:l0 ex:comment ex:m0 .",
    );
    for i in 0..64 {
        writeln!(
            data,
            "ex:f{i} ex:post ex:m{i} ; ex:mod ex:u{i} .
            ex:u{i} ex:city ex:x ; ex:likes ex:l{i} .
            ex:m{i} ex:tag ex:t ; ex:creator ex:u{i} .
            ex:l{i} ex:postLink ex:m{i} .
            ex:u{i} ex:knows ex:u{}, ex:u{}, ex:u{} .",
            (i + 1) % 64,
            (i + 2) % 64,
            (i + 3) % 64
        )
        .unwrap();
    }
    load(&store, &data, RdfFormat::Turtle);
    store.compact().unwrap();
    let snap = store.snapshot();
    let off = Optimizations {
        batched_paths: false,
        ..Optimizations::ALL
    };
    let queries = [
        (
            "BI03",
            "SELECT ?forum (COUNT(DISTINCT ?msg) AS ?n) WHERE {
            ?forum ex:post ?post ; ex:mod ?mod . ?mod ex:city/ex:country ?country .
            ?country ex:name 'here' . ?msg ex:reply* ?post . ?msg ex:tag ?tag . ?tag ex:name 'tag'
        } GROUP BY ?forum",
        ),
        (
            "BI06",
            "SELECT ?person (COUNT(DISTINCT ?liker) AS ?n) WHERE {
            ?tag ex:name 'tag' . ?msg ex:tag ?tag ; ex:creator ?person .
            ?liker ex:likes ?like . ?like ex:postLink|ex:comment ?msg
        } GROUP BY ?person",
        ),
        (
            "BI10",
            "SELECT ?expert ?name (COUNT(DISTINCT ?msg) AS ?n) WHERE {
            VALUES ?src { ex:src }
            ?src (ex:knows/ex:knows|ex:knows/ex:knows/ex:knows) ?expert .
            FILTER(?src != ?expert)
            ?expert ex:city/ex:country ?country . ?country ex:name 'here' .
            ?msg ex:creator ?expert ; ex:tag ?tag . ?tag ex:name ?name
        } GROUP BY ?expert ?name",
        ),
        (
            "IC1",
            "SELECT ?dst ?distance WHERE {
            VALUES ?src { ex:src }
            { SELECT ?src ?dst (MIN(?d) AS ?distance) WHERE {
                { ?src ex:knows ?dst BIND(1 AS ?d) } UNION
                { ?src ex:knows/ex:knows ?dst BIND(2 AS ?d) } UNION
                { ?src ex:knows/ex:knows/ex:knows ?dst BIND(3 AS ?d) }
                FILTER(?src != ?dst)
            } GROUP BY ?src ?dst }
        }",
        ),
    ];
    for (name, body) in queries {
        let text = format!("{PREFIXES}{body}");
        let opts = QueryOptions {
            no_cache: true,
            max_rows: Some(320),
            ..Default::default()
        };
        let generic = QueryOptions {
            optimizations: Some(off),
            ..opts.clone()
        };
        let expected = answer(&snap, body, off);
        assert!(!expected.is_empty());
        assert!(
            matches!(query(snap.clone(), &text, &generic), Err(crate::Error::BudgetExceeded(b))
            if b.kind == crate::BudgetKind::Rows),
            "{name} control must exceed the cap"
        );
        let got = query(snap.clone(), &text, &opts).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(solutions(&got), expected, "{name}");
        assert!(
            !has_desc(got.plan(), "cross product"),
            "{name}: {:#?}",
            got.plan()
        );
        if name != "BI03" {
            assert!(has_op(got.plan(), "Union"), "{name}");
        }
        let mut cursor = select_cursor(
            snap.clone(),
            &text,
            &opts,
            &CursorOptions {
                batch_rows: 11,
                ..Default::default()
            },
        )
        .unwrap();
        let mut rows = Vec::new();
        while let Some(batch) = cursor.next_batch().unwrap() {
            for i in 0..batch.len() {
                rows.push(
                    batch
                        .row(i)
                        .unwrap()
                        .values()
                        .iter()
                        .map(|v| v.as_ref().map_or("UNDEF".to_string(), ToString::to_string))
                        .collect::<Vec<_>>()
                        .join(" "),
                );
            }
        }
        rows.sort();
        assert_eq!(rows, expected, "{name} cursor");
    }
    // Preserve alternative overlap, repeated walks, and once-only VALUES
    // multiplicity. Open sources and a hidden subselect key must not be bound.
    for body in [
        "SELECT ?msg ?like WHERE { ?liker ex:likes ?like . ?like ex:postLink|ex:comment ?msg . ?msg ex:tag ?tag }",
        "SELECT ?dst (COUNT(*) AS ?ways) WHERE { VALUES ?src { ex:src ex:src }
            ?src (ex:knows/ex:knows|ex:knows/ex:knows/ex:knows) ?dst } GROUP BY ?dst",
        "SELECT ?dst (COUNT(DISTINCT ?other) AS ?n) WHERE { VALUES ?src { ex:src ex:src }
            ?src (ex:knows|ex:knows/ex:knows) ?dst . ?src (ex:knows|ex:knows/ex:knows) ?other
            FILTER(?dst != ?other) } GROUP BY ?dst",
        "SELECT ?src ?dst WHERE { VALUES ?src { ex:src UNDEF } ?src (ex:knows|ex:knows/ex:knows) ?dst }",
        "SELECT ?src ?dst WHERE { VALUES ?src { ex:src } { SELECT DISTINCT ?dst WHERE {
            { ?src ex:knows ?dst } UNION { ?src ex:knows/ex:knows ?dst } } } }",
        "SELECT ?s ?o WHERE { ?s ex:tag ex:t . ?o ex:tag ex:t . ?s ^ex:reply* ?o . ?s ex:reply* ?o }",
    ] {
        assert_eq!(
            answer(&snap, body, Optimizations::ALL),
            answer(&snap, body, off),
            "{body}"
        );
    }
}

#[test]
fn wide_pure_star_has_bounded_depth_and_keeps_multiplicity() {
    fn height(node: &Node) -> usize {
        1 + node.children.iter().map(height).max().unwrap_or_default()
    }
    let mut data = String::from("<urn:a> <urn:p0> 2 . ");
    let mut query = String::from("SELECT ?s ?x0 ?x128 WHERE { ");
    for i in 0..129 {
        data.push_str(&format!("<urn:a> <urn:p{i}> 1 . "));
        query.push_str(&format!("?s <urn:p{i}> ?x{i} . "));
    }
    query.push('}');
    let store = Store::in_memory(StoreOptions::default());
    store
        .load(&[Source::from_bytes(
            data.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let snap = store.snapshot();
    let tree = plan(&snap, &query, Optimizations::ALL);
    assert!(height(&tree) <= 12, "height {}", height(&tree));
    let rows = answer(&snap, &query, Optimizations::ALL);
    assert_eq!(rows.len(), 2);
    assert_ne!(rows[0], rows[1]);
}

#[test]
fn wide_shuffled_chains_stay_connected_and_preserve_bags() {
    let store = Store::in_memory(StoreOptions::default());
    store
        .load(&[Source::from_bytes(
            b"<urn:a> <urn:p> <urn:b> . <urn:b> <urn:p> <urn:a> . <urn:a> <urn:q> 1, 2 .".to_vec(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let snap = store.snapshot();
    let mut text = String::from("SELECT ?v0 ?v4097 ?x WHERE { ?v0 <urn:q> ?x . ");
    for k in 0..4097 {
        let i = (k * 19) % 4097;
        text.push_str(&format!("?v{i} <urn:p> ?v{} . ", i + 1));
    }
    text.push_str("FILTER(?v4097 = <urn:b> || ?x = 3) }");
    let tree = plan(&snap, &text, Optimizations::ALL);
    assert!(tree.depth() < 48, "depth {}", tree.depth());
    assert_connected(&tree);
    let rows = answer(&snap, &text, Optimizations::ALL);
    assert_eq!(rows.len(), 2);
    assert_ne!(rows[0], rows[1]);
}

fn assert_connected(tree: &Node) {
    let mut todo = vec![tree];
    while let Some(node) = todo.pop() {
        assert!(!matches!(
            node.kind,
            super::plan::Kind::Join {
                algo: super::plan::JoinAlgo::Cross,
                ..
            }
        ));
        todo.extend(&node.children);
    }
}

fn check_hub(snap: &Arc<Snapshot>, text: &str) {
    let parsed = parse_query(text, None, &[]).unwrap();
    let bound = depth::check_query(&parsed).unwrap();
    depth::with_stack(bound, || {
        let tree = plan(snap, text, Optimizations::ALL);
        assert_connected(&tree);
        assert!(tree.depth() <= bound, "{} > {bound}", tree.depth());
    });
    let opts = QueryOptions {
        optimizations: Some(Optimizations::ALL),
        no_cache: true,
        max_rows_produced: Some(4096),
        ..Default::default()
    };
    let result = query(snap.clone(), text, &opts).unwrap();
    let expected = Some(oxrdf::Term::NamedNode(oxrdf::NamedNode::new_unchecked(
        "urn:s",
    )));
    assert_eq!(result.test_application_rows(), vec![vec![expected; 2]; 2]);
}

#[test]
fn wide_values_subquery_and_optional_hubs_preserve_duplicate_rows() {
    let store = Store::in_memory(StoreOptions::default());
    store
        .load(&[Source::from_bytes(
            b"<urn:s> <urn:p> <urn:o> . <urn:t> <urn:p> <urn:o> . <urn:s> <urn:q> 1 .".to_vec(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let snap = store.snapshot();
    let n = 257;
    let vars: String = (0..n).map(|i| format!("?v{i} ")).collect();
    let triples: String = (0..n)
        .map(|i| format!("?v{i} <urn:p> <urn:o> . "))
        .collect();
    let row = "<urn:s> ".repeat(n);
    let values = format!("VALUES ({vars}) {{ ({row}) ({row}) }}");
    for hub in [
        values.clone(),
        format!("{{ SELECT * {{ {values} }} LIMIT 2 }}"),
        format!("{{ {values} OPTIONAL {{ ?v0 <urn:q> ?extra }} }}"),
    ] {
        let text = format!("SELECT ?v0 ?v256 WHERE {{ {hub} {triples} }}");
        check_hub(&snap, &text);
    }
}

/// Each of the ten stars is smaller than the minimum balanced edge cut.
/// Only the hub restricts their two subjects to a single compatible one.
#[test]
fn wide_hub_joins_each_thirteen_pattern_star_on_its_key() {
    let store = Store::in_memory(StoreOptions::default());
    let data: String = (0..13)
        .map(|p| format!("<urn:s> <urn:p{p}> <urn:o> . <urn:t> <urn:p{p}> <urn:o> .\n"))
        .collect();
    store
        .load(&[Source::from_bytes(
            data.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let vars: String = (0..10).map(|v| format!("?v{v} ")).collect();
    let triples: String = (0..10)
        .flat_map(|v| (0..13).map(move |p| format!("?v{v} <urn:p{p}> <urn:o> . ")))
        .collect();
    let row = "<urn:s> ".repeat(10);
    let values = format!("VALUES ({vars}) {{ ({row}) ({row}) }}");
    for hub in [
        values.clone(),
        format!("{{ SELECT * {{ {values} }} LIMIT 2 }}"),
    ] {
        check_hub(
            &store.snapshot(),
            &format!("SELECT ?v0 ?v9 {{ {hub} {triples} }}"),
        );
    }
}

/// The intact VALUES input holds every column in the singleton. Splitting
/// the latter used to add a long sequence of joins below the depth check.
#[test]
fn wide_singleton_beside_an_intact_hub_respects_the_stack_bound() {
    let store = Store::in_memory(StoreOptions::default());
    store
        .load(&[Source::from_bytes(
            b"<urn:s> <urn:p> <urn:o> . <urn:t> <urn:p> <urn:o> .".to_vec(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let width = 900;
    let vars: String = (0..width).map(|i| format!("?v{i} ")).collect();
    let row = "<urn:s> ".repeat(width);
    let branches: String = (0..127)
        .map(|i| format!("?v{i} <urn:p> <urn:o> . "))
        .collect();
    for (extra_var, extra_value) in [("", ""), ("?extra", "<urn:s>")] {
        let q = format!(
            "SELECT ?v0 WHERE {{
            VALUES ({vars}?z) {{ ({row}UNDEF) }}
            VALUES ({vars}{extra_var}) {{ ({row}{extra_value}) }}
            {branches} }}"
        );
        let bound = depth::check_query(&parse_query(&q, None, &[]).unwrap()).unwrap();
        depth::with_stack(bound, || {
            let tree = plan(&store.snapshot(), &q, Optimizations::ALL);
            assert!(tree.depth() <= bound, "{} > {bound}", tree.depth());
            assert_connected(&tree);
            if extra_var.is_empty() {
                assert!(
                    tree.depth() <= 260,
                    "unnecessary projection chain of depth {}",
                    tree.depth()
                );
            } else {
                // This singleton is not covered. The walk has to allow
                // for its projections even before it knows the join order.
                assert!(bound >= 2 * (width / 3));
            }
        });
    }
}

#[test]
fn wide_hub_charges_retained_join_metadata_while_planning() {
    let store = Store::in_memory(StoreOptions::default());
    store
        .load(&[Source::from_bytes(
            b"<urn:s> <urn:p> <urn:o> . <urn:t> <urn:p> <urn:o> .".to_vec(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let width = 513;
    let vars: String = (0..width).map(|i| format!("?v{i} ")).collect();
    let row = "<urn:s> ".repeat(width);
    let branches: String = (0..width)
        .map(|i| format!("?v{i} <urn:p> <urn:o> . "))
        .collect();
    let q = format!("SELECT ?v0 WHERE {{ VALUES ({vars}) {{ ({row}) ({row}) }} {branches} }}");
    let parsed = parse_query(&q, None, &[]).unwrap();
    let bound = depth::check_query(&parsed).unwrap();
    depth::with_stack(bound, || {
        for limit in [2 << 20, 64 << 20] {
            let (pattern, dataset, base) = split(&parsed);
            let opts = QueryOptions {
                max_memory_bytes: Some(limit),
                no_cache: true,
                ..Default::default()
            };
            let ctx = make_ctx(store.snapshot(), &opts, dataset, base).unwrap();
            let result = Planner::new(&ctx).plan(pattern, &ActiveGraph::Default, Vec::new());
            if limit == 2 << 20 {
                assert!(
                    matches!(result, Err(Error::BudgetExceeded(b)) if b.kind == crate::BudgetKind::Memory)
                );
                assert_eq!(ctx.plan_lease_count(), 0);
            } else {
                let tree = result.unwrap();
                assert_connected(&tree);
                // Even just the two variable lists span every key at each join.
                assert!(
                    ctx.live_bytes()
                        >= (2 * width * width * size_of::<super::table::VarId>()) as u64
                );
            }
        }
    });
}

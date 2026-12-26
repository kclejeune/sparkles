//! The live progress of a query's operators (spec U04 §3): its counts are the executed
//! plan's, its costs add up to the query's, and a query without it carries nothing.

use super::super::cursor::{CursorOptions, QueryExecution, query_execution};
use super::super::{ExecutionMode, QueryOptions, query};
use super::*;
use crate::access::{GraphAccess, GraphRule, Graphs};
use crate::io::{RdfFormat, Source};
use crate::spill::{Spill, SpillOptions};
use crate::store::{Store, StoreOptions};
use serde_json::Value;

const WAIT: &str = "http://jena.apache.org/ARQ/function#wait";

/// A store without the full-result cache, so that every query runs its operators.
fn people(n: usize) -> Store {
    people_with(
        n,
        StoreOptions {
            result_cache_bytes: 0,
            ..Default::default()
        },
    )
}

fn people_with(n: usize, options: StoreOptions) -> Store {
    let mut data = String::from("@prefix ex: <http://ex.org/> .\n");
    for i in 0..n {
        data.push_str(&format!(
            "ex:p{i} ex:age {} ; ex:name \"n{i}\" ; ex:team ex:t{} .\n",
            i % 90,
            i % 7
        ));
    }
    let store = Store::in_memory(options);
    store
        .load_base(&[Source::from_bytes(
            data.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    store
}

fn watched() -> (Arc<Progress>, QueryOptions) {
    let progress = Progress::new();
    let options = QueryOptions {
        prefixes: vec![("ex".into(), "http://ex.org/".into())],
        progress: Some(progress.clone()),
        ..Default::default()
    };
    (progress, options)
}

fn open(store: &Store, q: &str, options: &QueryOptions) -> crate::Result<QueryExecution> {
    let cursor = CursorOptions {
        batch_rows: 100,
        ..Default::default()
    };
    query_execution(store.snapshot(), q, options, &cursor, ExecutionMode::Auto)
}

/// Read an open query to its end, and return how many solutions or triples it had.
fn drain(execution: &mut QueryExecution) -> crate::Result<usize> {
    let mut rows = 0;
    match execution {
        QueryExecution::Select(c) => {
            while let Some(batch) = c.next_batch()? {
                rows += batch.len();
            }
        }
        QueryExecution::Graph(c) => {
            while let Some(batch) = c.next_batch()? {
                rows += batch.len();
            }
        }
        _ => {}
    }
    Ok(rows)
}

/// Every operator of an ended query agrees with its executed plan: the ids, the names, the
/// rows and which ones did not run.
#[track_caller]
fn agrees(s: &ProgressSnapshot) {
    fn walk<'a>(plan: &'a Value, out: &mut Vec<&'a Value>) {
        out.push(plan);
        for child in plan["children"].as_array().unwrap() {
            walk(child, out);
        }
    }
    let plan: Value = serde_json::from_str(s.plan.as_ref().expect("a plan").get()).unwrap();
    let mut planned = Vec::new();
    walk(&plan, &mut planned);
    let written: std::collections::BTreeMap<_, _> = planned
        .iter()
        .map(|p| (p["id"].as_str().unwrap().to_string(), *p))
        .collect();
    assert_eq!(written.len(), s.nodes.len(), "{plan:#}\n{:#?}", s.nodes);
    for node in &s.nodes {
        // a plan node holds its operator's own fields one level down
        let p = &written[&*node.id]["operator"];
        assert_eq!(p["operator"], *node.operator, "{}", node.id);
        if p.get("skipped").is_some() {
            assert_eq!(node.state, NodeState::Skipped, "{p:#}");
        } else {
            let rows = p["actualRows"].as_i64().unwrap().max(0) as u64;
            assert_eq!(node.rows, rows, "{p:#}\n{node:#?}");
        }
    }
}

fn node<'a>(s: &'a ProgressSnapshot, operator: &str) -> &'a NodeProgress {
    s.nodes
        .iter()
        .find(|n| n.operator.contains(operator))
        .unwrap_or_else(|| panic!("no {operator} in {:#?}", s.nodes))
}

#[test]
fn ended_queries_report_the_counts_of_their_executed_plan() {
    let store = people(3000);
    for (q, rows) in [
        ("SELECT * { ?p ex:age ?a }", 3000),
        ("SELECT * { ?p ex:age ?a FILTER(?a >= 45) }", 1485),
        (
            "SELECT * { ?p ex:age ?a ; ex:name ?n ; ex:team ex:t1 }",
            429,
        ),
        ("SELECT ?p { ?p ex:age ?a } ORDER BY DESC(?a) ?p", 3000),
        ("SELECT DISTINCT ?a { ?p ex:age ?a }", 90),
        (
            "SELECT ?t (COUNT(*) AS ?n) { ?p ex:team ?t ; ex:age ?a } GROUP BY ?t",
            7,
        ),
        (
            "SELECT * { ?p ex:team ex:t1 OPTIONAL { ?p ex:none ?x } }",
            429,
        ),
        ("SELECT * { { ?p ex:age 3 } UNION { ?p ex:age 4 } }", 68),
        ("SELECT * { ?p ex:age 3 MINUS { ?p ex:team ex:t3 } }", 29),
        ("SELECT * { ?p ex:none ?x ; ex:age ?a }", 0),
        ("SELECT * { VALUES ?a { 1 2 } ?p ex:age ?a }", 68),
        ("SELECT * { ex:p1 (ex:age|ex:team)+ ?x }", 2),
        ("SELECT * { ?p ex:age ?a } LIMIT 10", 10),
        (
            "CONSTRUCT { ?p ex:old ?a } { ?p ex:age ?a FILTER(?a >= 45) }",
            1485,
        ),
    ] {
        let (progress, options) = watched();
        let mut execution = open(&store, q, &options).unwrap();
        let before = progress.snapshot();
        assert!(before.plan.is_some() && before.outcome.is_none(), "{q}");
        assert!(before.nodes.iter().all(|n| n.rows == 0), "{q}");
        assert_eq!(drain(&mut execution).unwrap(), rows, "{q}");
        let s = progress.snapshot();
        assert_eq!(s.outcome, Some(Outcome::Ok), "{q}");
        assert_eq!(s.rows_sent, rows as u64, "{q}");
        assert_eq!(s.nodes[0].rows, rows as u64, "{q}");
        assert!(
            s.nodes
                .iter()
                .all(|n| matches!(n.state, NodeState::Done | NodeState::Skipped)),
            "{q}: {:#?}",
            s.nodes
        );
        agrees(&s);
        // the plan the caller gets is the one the progress ends with
        assert_eq!(s.plan.unwrap().get(), execution.plan_json().unwrap(), "{q}");
    }
}

#[test]
fn asks_and_collected_queries_report_too() {
    let store = people(500);
    let (progress, options) = watched();
    let r = query(store.snapshot(), "SELECT * { ?p ex:age ?a }", &options).unwrap();
    assert_eq!(r.rows().unwrap().into_iter().count(), 500);
    let s = progress.snapshot();
    assert_eq!((s.outcome, s.rows_sent), (Some(Outcome::Ok), 500));
    agrees(&s);

    let (progress, options) = watched();
    let ask = "ASK { ?p ex:age ?a FILTER(?a = 7) }";
    let r = query(store.snapshot(), ask, &options).unwrap();
    assert!(r.boolean);
    let s = progress.snapshot();
    assert_eq!(s.outcome, Some(Outcome::Ok));
    assert!(!s.nodes.is_empty());
}

#[test]
fn a_running_query_shows_rows_between_batches() {
    let store = people(3000);
    let (progress, options) = watched();
    let mut execution = open(&store, "SELECT * { ?p ex:age ?a }", &options).unwrap();
    let QueryExecution::Select(cursor) = &mut execution else {
        panic!("a SELECT")
    };
    let mut sent = 0;
    let mut fraction = 0.0;
    for _ in 0..3 {
        sent += cursor.next_batch().unwrap().unwrap().len() as u64;
        let s = progress.snapshot();
        assert_eq!(s.outcome, None);
        assert_eq!(s.rows_sent, sent);
        assert!(s.nodes[0].rows >= sent);
        assert_eq!(s.nodes[0].state, NodeState::Running);
        assert!(s.nodes[0].started_ms.is_some());
        let scan = s.nodes.last().unwrap();
        let now = scan.fraction.expect("a base scan knows its position");
        assert!(now >= fraction && now < 1.0, "{now} after {fraction}");
        fraction = now;
    }
    assert!(fraction > 0.0);
    // its consumer goes away
    drop(execution);
    assert_eq!(progress.snapshot().outcome, Some(Outcome::Cancelled));
}

#[test]
fn a_query_without_progress_attaches_nothing() {
    let store = people(500);
    let q = "SELECT * { ?p ex:age ?a ; ex:name ?n FILTER(?a > 10) } ORDER BY ?n";
    let (progress, mut options) = watched();
    let mut on = open(&store, q, &options).unwrap();
    let QueryExecution::Select(cursor) = &on else {
        panic!("a SELECT")
    };
    assert_eq!(cursor.watched_operators(), progress.snapshot().nodes.len());
    let rows = drain(&mut on).unwrap();

    options.progress = None;
    let mut off = open(&store, q, &options).unwrap();
    let QueryExecution::Select(cursor) = &off else {
        panic!("a SELECT")
    };
    assert_eq!(cursor.watched_operators(), 0);
    READINGS.set(0);
    assert_eq!(drain(&mut off).unwrap(), rows);
    // it never read the meters, on the thread that pulls every operator
    assert_eq!(READINGS.get(), 0);
}

#[test]
fn a_progress_follows_the_first_query_only() {
    let store = people(200);
    let (progress, options) = watched();
    query(store.snapshot(), "SELECT * { ?p ex:age ?a }", &options).unwrap();
    let first = progress.snapshot();
    query(store.snapshot(), "SELECT * { ?p ex:age 3 }", &options).unwrap();
    let second = progress.snapshot();
    assert_eq!(first.nodes, second.nodes);
    assert_eq!(first.elapsed_ms, second.elapsed_ms);
}

#[test]
fn the_slow_operator_is_the_hotspot() {
    let store = people(40);
    let (progress, options) = watched();
    let q = format!("SELECT * {{ ?p ex:age ?a ; ex:name ?n FILTER(<{WAIT}>(?a - ?a + 3)) }}");
    let mut execution = open(&store, &q, &options).unwrap();
    assert_eq!(drain(&mut execution).unwrap(), 40);
    let s = progress.snapshot();
    agrees(&s);
    let hot = &s.hotspots[0];
    assert!(hot.hot && hot.share > HOT_SHARE, "{:#?}", s.hotspots);
    let slow = s.nodes.iter().find(|n| n.id == hot.id).unwrap();
    // 40 rows of 3 ms each. The thread sleeps, so it uses no processor time.
    assert!(slow.self_ms >= 120.0, "{slow:#?}");
    assert_eq!(slow.cpu_ms.is_some(), processor::MEASURED);
    assert!(
        slow.cpu_ms.is_none_or(|cpu| cpu < slow.self_ms / 2.0),
        "{slow:#?}"
    );
    assert!(s.hotspots.len() <= MAX_HOTSPOTS);
    assert!(s.hotspots.iter().skip(1).all(|h| !h.hot));
    assert!(s.hotspots.is_sorted_by(|a, b| a.self_ms >= b.self_ms));
    // the time of the operators themselves adds up to the root's
    let own: f64 = s.nodes.iter().map(|n| n.self_ms).sum();
    assert!(
        (own - s.nodes[0].total_ms).abs() < 0.01,
        "{own} {:#?}",
        s.nodes[0]
    );
    assert!(s.nodes[0].total_ms <= s.elapsed_ms as f64 + 1.0);
}

#[test]
fn the_operator_at_work_is_seen_from_another_thread() {
    let store = people(100);
    let (progress, options) = watched();
    let q = format!("SELECT * {{ ?p ex:age ?a FILTER(<{WAIT}>(?a - ?a + 5)) }} ORDER BY ?a");
    let seen = std::thread::scope(|scope| {
        let running = scope.spawn(|| {
            let mut execution = open(&store, &q, &options)?;
            drain(&mut execution)
        });
        // The sort reads all of its input in its first pull, which takes half a second.
        let seen = loop {
            let s = progress.snapshot();
            assert!(s.outcome.is_none(), "it ended before it was seen");
            if s.hotspots.first().is_some_and(|h| h.self_ms > 50.0) {
                break s;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(running.join().unwrap().unwrap(), 100);
        seen
    });
    assert!(seen.hotspots[0].hot, "{:#?}", seen.hotspots);
    assert_eq!(seen.rows_sent, 0);
    assert_eq!(seen.nodes[0].state, NodeState::Running);
}

#[test]
fn spilled_bytes_and_memory_belong_to_the_operator_that_used_them() {
    let store = people(60_000);
    let dir = tempfile::tempdir().unwrap();
    let (progress, mut options) = watched();
    options.max_memory_bytes = Some(8 << 20);
    options.spill = Some(
        Spill::open(&SpillOptions {
            dir: dir.path().to_path_buf(),
            max_bytes: 1 << 30,
            query_bytes: 1 << 30,
            min_free_bytes: 0,
            encrypted: false,
        })
        .unwrap(),
    );
    let q = "SELECT * { ?p ex:name ?n } ORDER BY DESC(?n)";
    let mut execution = open(&store, q, &options).unwrap();
    assert_eq!(drain(&mut execution).unwrap(), 60_000);
    let s = progress.snapshot();
    agrees(&s);
    let sort = node(&s, "OrderBy");
    let spilled = sort.spilled_bytes.unwrap();
    assert!(spilled > 0, "{:#?}", s.nodes);
    assert_eq!(s.spilled_bytes, Some(spilled));
    let peak = sort.memory_peak_bytes.unwrap();
    // the rows that it gathers for a run, two ids each, as its input hands them over
    assert!(peak > 1 << 18, "{sort:#?}");
    for other in s.nodes.iter().filter(|n| n.id != sort.id) {
        assert_eq!(other.spilled_bytes.unwrap_or(0), 0, "{other:#?}");
        assert!(other.memory_peak_bytes.unwrap_or(0) < peak, "{other:#?}");
    }
    // an ended query holds nothing
    assert_eq!(s.operator_memory_bytes, Some(0));
}

#[test]
fn failures_have_their_own_outcomes() {
    let store = people(3000);
    let slow = format!("SELECT * {{ ?p ex:age ?a FILTER(<{WAIT}>(5)) }}");
    let outcome = |q: &str, options: QueryOptions, progress: &Progress| {
        let failed = open(&store, q, &options).and_then(|mut e| drain(&mut e));
        assert!(failed.is_err(), "{q}");
        progress.snapshot().outcome
    };
    let (progress, mut options) = watched();
    options.timeout = Some(Duration::from_millis(60));
    assert_eq!(outcome(&slow, options, &progress), Some(Outcome::Timeout));

    let (progress, mut options) = watched();
    let cancel = Arc::new(AtomicBool::new(false));
    options.cancel = Some(cancel.clone());
    std::thread::scope(|scope| {
        scope.spawn(|| {
            while !progress.is_planned() {
                std::thread::sleep(Duration::from_millis(1));
            }
            cancel.store(true, Ordering::Relaxed);
        });
        assert_eq!(outcome(&slow, options, &progress), Some(Outcome::Cancelled));
    });

    let (progress, mut options) = watched();
    options.max_memory_bytes = Some(200_000);
    let sort = "SELECT * { ?p ex:name ?n } ORDER BY DESC(?n)";
    assert_eq!(outcome(sort, options, &progress), Some(Outcome::Budget));

    let (progress, options) = watched();
    assert_eq!(
        outcome("SELECT * { ?p", options, &progress),
        // no query ran, so nothing took the progress
        None
    );
    progress.seal(false, false);
    assert_eq!(progress.snapshot().outcome, Some(Outcome::Error));
}

#[test]
fn only_a_consumer_that_got_what_it_asked_for_ends_ok() {
    use super::super::results::{CursorWriteOptions, CursorWriter, Format, SolutionsFormat};
    let store = people(3000);
    let select = "SELECT * { ?p ex:age ?a }";
    let construct = "CONSTRUCT { ?p ex:old ?a } { ?p ex:age ?a }";
    for q in [select, construct] {
        // closed, or dropped, before its last row
        for close in [true, false] {
            let (progress, options) = watched();
            let mut execution = open(&store, q, &options).unwrap();
            match &mut execution {
                QueryExecution::Select(c) => drop(c.next_batch().unwrap().unwrap()),
                QueryExecution::Graph(c) => drop(c.next_batch().unwrap().unwrap()),
                _ => panic!("a cursor"),
            }
            if close {
                execution.close();
            } else {
                drop(execution);
            }
            let s = progress.snapshot();
            assert_eq!(s.outcome, Some(Outcome::Cancelled), "{q} {close}");
            assert!(s.nodes.iter().any(|n| n.state == NodeState::Running));
            agrees(&s);
        }
    }
    // closed before its first row
    let (progress, options) = watched();
    open(&store, select, &options).unwrap().close();
    assert_eq!(progress.snapshot().outcome, Some(Outcome::Cancelled));

    // a writer that sends some of the rows, and an ASK, have enough
    let (progress, options) = watched();
    let QueryExecution::Select(cursor) = open(&store, select, &options).unwrap() else {
        panic!("a SELECT")
    };
    let options = CursorWriteOptions {
        format: Format::Solutions(SolutionsFormat::Json),
        send: Some(10),
        prefixes: Vec::new(),
        metadata: None,
        ledger: None,
    };
    let mut out = Some(Vec::<u8>::new());
    CursorWriter::select(*cursor, options)
        .finish(&mut out)
        .unwrap();
    let s = progress.snapshot();
    assert_eq!(s.outcome, Some(Outcome::Ok));
    assert!(s.nodes.iter().all(|n| n.state != NodeState::Running));

    let (progress, options) = watched();
    let ask = open(&store, "ASK { ?p ex:age ?a }", &options).unwrap();
    let s = progress.snapshot();
    assert_eq!(s.outcome, Some(Outcome::Ok));
    assert!(s.nodes.iter().all(|n| n.state != NodeState::Running));
    // what its caller settles on is final
    progress.conclude(Outcome::Budget);
    drop(ask);
    progress.seal(true, true);
    assert_eq!(progress.snapshot().outcome, Some(Outcome::Budget));
}

#[test]
fn a_preview_concludes_that_it_has_enough() {
    let store = people(3000);
    let (progress, options) = watched();
    let mut execution = open(&store, "SELECT * { ?p ex:age ?a }", &options).unwrap();
    let QueryExecution::Select(cursor) = &mut execution else {
        panic!("a SELECT")
    };
    cursor.next_batch().unwrap().unwrap();
    execution.close();
    assert_eq!(progress.snapshot().outcome, Some(Outcome::Cancelled));
    progress.conclude(Outcome::Ok);
    let s = progress.snapshot();
    assert_eq!(s.outcome, Some(Outcome::Ok));
    assert!(s.nodes.iter().all(|n| n.state != NodeState::Running));
}

#[test]
fn the_plan_and_its_operators_are_charged_to_the_query() {
    let store = people(500);
    let mut q = String::from("SELECT * { { ?p ex:name ?a }");
    for n in 0..60 {
        q.push_str(&format!(" UNION {{ ?p ex:age ?a FILTER(?a > {n}) }}"));
    }
    q.push_str(" }");
    let held = |options: &QueryOptions| {
        let execution = open(&store, &q, options).unwrap();
        let QueryExecution::Select(cursor) = &execution else {
            panic!("a SELECT")
        };
        cursor.memory_meter().live_bytes()
    };
    let (progress, options) = watched();
    let with = held(&options);
    let written = progress.snapshot().plan.unwrap().get().len() as u64;
    let kept = progress.retained_bytes();
    assert!(written > 10_000 && kept > written, "{written} {kept}");
    let without = held(&QueryOptions {
        progress: None,
        ..options.clone()
    });
    assert!(with >= without + written, "{with} {without} {written}");

    // a budget that has room for the query, and not for its plan
    let (progress, mut options) = watched();
    options.max_memory_bytes = Some(without + written / 2);
    let refused = open(&store, &q, &options).err().expect("a refusal");
    assert!(matches!(refused, Error::BudgetExceeded(_)), "{refused}");
    let s = progress.snapshot();
    assert_eq!(s.outcome, Some(Outcome::Budget));
    assert!(s.plan.is_none() && s.nodes.is_empty());
}

#[test]
fn operators_found_while_the_query_runs_are_admitted_too() {
    let store = people(10);
    let (progress, options) = watched();
    let execution = open(&store, "SELECT * { ?p ex:age ?a }", &options).unwrap();
    let info = PlanInfo {
        operator: "x".repeat(1000),
        ..Default::default()
    };
    let before = progress.retained_bytes();
    let mut live = progress.live.lock();
    let known = live.nodes.len();
    for index in 0..100 {
        assert!(live.add(Some(0), 1000 + index, &Bare(&info)).is_some());
    }
    assert!(live.admitted >= live.node_bytes);
    let charged: u64 = live.node_leases.iter().map(|lease| lease.bytes).sum();
    assert_eq!(charged, live.admitted);
    drop(live);
    assert!(progress.retained_bytes() > before + 100_000);
    // once the end is published, the progress does not grow, and its keeper releases it
    progress.seal(false, false);
    assert!(progress.live.lock().leased() >= charged);
    progress.release();
    let mut live = progress.live.lock();
    assert!(live.node_leases.is_empty() && live.plan_lease.is_none());
    assert!(live.add(Some(0), 2000, &Bare(&info)).is_none());
    assert_eq!(live.nodes.len(), known + 100);
    drop(live);
    drop(execution);
    assert_eq!(progress.snapshot().outcome, Some(Outcome::Cancelled));
}

#[test]
fn the_memory_stays_charged_until_the_progress_is_released() {
    use super::super::pool::{GRANULE, QueryPool};
    let store = people(500);
    for q in [
        "SELECT * { ?p ex:age ?a ; ex:name ?n }",
        "CONSTRUCT { ?p ex:old ?a } { ?p ex:age ?a }",
    ] {
        // the pool has room for a grant of the progress alone, or not
        for room in [true, false] {
            for complete in [true, false] {
                let case = format!("{q} {room} {complete}");
                let pool = QueryPool::new(16 * GRANULE);
                let (progress, mut options) = watched();
                options.pool = Some(pool.clone());
                let mut execution = open(&store, q, &options).unwrap();
                match &mut execution {
                    QueryExecution::Select(c) => drop(c.next_batch().unwrap().unwrap()),
                    QueryExecution::Graph(c) => drop(c.next_batch().unwrap().unwrap()),
                    _ => panic!("a cursor"),
                }
                if complete {
                    drain(&mut execution).unwrap();
                }
                let rest = (!room && !complete)
                    .then(|| pool.try_grant(pool.capacity() - pool.granted()).unwrap());
                drop(execution);
                drop(options);
                drop(rest);

                // the cursor and its context are gone, and a response may still be unread
                let kept = progress.retained_bytes() - size_of::<Progress>() as u64;
                assert!(kept > 0);
                assert!(pool.granted() >= kept, "{case}: {}", pool.granted());
                if room {
                    // no more than that is held, so a slow reader costs others little
                    assert!(pool.granted() < GRANULE, "{case}: {}", pool.granted());
                }
                progress.seal(!complete, false);
                assert!(pool.granted() >= kept, "{case}");
                progress.release();
                assert_eq!(pool.granted(), 0, "{case}");
                assert!(progress.snapshot().plan.is_some());
            }
        }
    }
    // without a keeper it goes with the progress
    let pool = QueryPool::new(16 * GRANULE);
    let (progress, mut options) = watched();
    options.pool = Some(pool.clone());
    drain(&mut open(&store, "SELECT * { ?p ex:age ?a }", &options).unwrap()).unwrap();
    drop(options);
    assert!(pool.granted() > 0);
    drop(progress);
    assert_eq!(pool.granted(), 0);
}

#[test]
fn a_published_end_does_not_change() {
    let store = people(3000);
    let written = |progress: &Progress| serde_json::to_value(progress.snapshot()).unwrap();
    for q in [
        "SELECT * { ?p ex:age ?a FILTER(?a > 3) }",
        "CONSTRUCT { ?p ex:old ?a } { ?p ex:age ?a }",
    ] {
        let (progress, options) = watched();
        let mut execution = open(&store, q, &options).unwrap();
        match &mut execution {
            QueryExecution::Select(c) => drop(c.next_batch().unwrap().unwrap()),
            QueryExecution::Graph(c) => drop(c.next_batch().unwrap().unwrap()),
            _ => panic!("a cursor"),
        }
        // the reader goes away while the producer works
        progress.seal(true, false);
        let end = written(&progress);
        assert_eq!(end["outcome"], "cancelled");
        drain(&mut execution).unwrap();
        progress.fail(&Error::Timeout);
        progress.conclude(Outcome::Error);
        drop(execution);
        assert_eq!(written(&progress), end, "{q}");
    }
    // it goes away when the cursor has ended, and before it read the answer
    let (progress, options) = watched();
    drain(&mut open(&store, "SELECT * { ?p ex:age ?a }", &options).unwrap()).unwrap();
    assert_eq!(progress.snapshot().outcome, Some(Outcome::Ok));
    progress.seal(true, false);
    progress.conclude(Outcome::Ok);
    assert_eq!(progress.snapshot().outcome, Some(Outcome::Cancelled));
    // a failure of the transfer replaces the outcome of the query, and nothing replaces it
    let (progress, options) = watched();
    drain(&mut open(&store, "SELECT * { ?p ex:age ?a }", &options).unwrap()).unwrap();
    progress.seal_failed(Outcome::Timeout);
    let end = written(&progress);
    assert_eq!(end["outcome"], "timeout");
    progress.conclude(Outcome::Cancelled);
    progress.seal_failed(Outcome::Error);
    progress.seal(true, true);
    assert_eq!(written(&progress), end);
}

/// The end can be published after the plan is and before every operator has its handle.
#[test]
fn operators_that_register_after_the_end_do_not_change_it() {
    let store = people(500);
    let q = "SELECT * { ?p ex:age ?a FILTER(?a > 3) }";
    let (_, options) = watched();
    let execution = open(&store, q, &options).unwrap();
    let QueryExecution::Select(cursor) = &execution else {
        panic!("a SELECT")
    };
    let mut plan = CursorPlan::default();
    plan.children.push(cursor.plan().clone());
    let ctx = Arc::new(Ctx::new(store.snapshot()));
    let written = |progress: &Progress| serde_json::to_value(progress.snapshot()).unwrap();
    for sealed in [true, false] {
        let progress = Progress::new();
        let root = progress.plan(&ctx, &plan).unwrap().unwrap();
        if sealed {
            progress.seal(true, true);
        }
        let before = written(&progress);
        assert!(
            before["nodes"][1].get("memoryBytes").is_none(),
            "{before:#}"
        );
        let child = root.child(0).unwrap();
        if sealed {
            assert_eq!(written(&progress), before);
        } else {
            assert!(written(&progress)["nodes"][1].get("memoryBytes").is_some());
        }
        drop(child);
    }
}

#[test]
fn a_plan_is_measured_without_allocating() {
    let store = people(500);
    let (_, options) = watched();
    let q = "SELECT * { ?p ex:age ?a ; ex:name ?n OPTIONAL { ?p ex:team ?t } FILTER(?a > 3) }";
    let execution = open(&store, q, &options).unwrap();
    let QueryExecution::Select(cursor) = &execution else {
        panic!("a SELECT")
    };
    let planned = cursor.plan().clone();
    let text = serde_json::to_string(&planned).unwrap();
    assert!(text.contains(r#""patterns":[{"#), "{text}");
    // the last child has an index of two digits
    let mut wide = planned.clone();
    wide.children = vec![planned.clone(); 11];
    // too deep for ids
    let mut deep = CursorPlan::default();
    for _ in 0..MAX_ID_DEPTH {
        deep = CursorPlan {
            children: vec![deep],
            ..Default::default()
        };
    }
    for plan in [&planned, &wide, &deep] {
        let (bytes, stats) = crate::test_alloc::record_alloc_stats(|| written_bytes(plan));
        assert_eq!(stats.total_alloc, 0);
        let text = serde_json::to_string(plan).unwrap();
        assert_eq!(bytes, Some(text.len() as u64));
    }
    let value = serde_json::to_value(&wide).unwrap();
    assert_eq!(value["id"], "0");
    assert_eq!(value["children"][10]["id"], "0.10");
    assert_eq!(value["children"][10]["operator"]["id"], "0.10");
    assert_eq!(value["children"][10]["children"][0]["id"], "0.10.0");
    let text = serde_json::to_string(&deep).unwrap();
    assert!(text.starts_with(r#"{"planFormat":2,"#) && !text.contains(r#""id""#));
    // one level less has them
    let text = serde_json::to_string(&deep.children[0]).unwrap();
    assert!(text.contains(&format!(r#""id":"0{}""#, ".0".repeat(MAX_ID_DEPTH - 1))));
}

#[test]
fn a_view_that_hides_graphs_hides_the_counters() {
    let store = people(500);
    let (progress, mut options) = watched();
    let rule = Graphs::Only(GraphRule::new(["default"], &[]));
    options.graphs = Some(Arc::new(GraphAccess {
        read: rule.clone(),
        write: rule,
        triples: None,
        views: Default::default(),
    }));
    let mut execution = open(&store, "SELECT * { ?p ex:age ?a } ORDER BY ?a", &options).unwrap();
    assert_eq!(drain(&mut execution).unwrap(), 500);
    let s = progress.snapshot();
    assert_eq!(s.nodes[0].rows, 500);
    assert_eq!((s.operator_memory_bytes, s.spilled_bytes), (None, None));
    for n in &s.nodes {
        assert_eq!(
            (n.cpu_ms, n.memory_bytes, n.memory_peak_bytes),
            (None, None, None)
        );
        assert_eq!((n.spilled_bytes, n.fraction), (None, None));
        assert_eq!(n.over_estimate, None);
    }
}

#[test]
fn a_cached_answer_ran_no_operator_below_its_root() {
    // every answer is cached, however fast this host computes it
    let store = people_with(
        500,
        StoreOptions {
            result_cache_min_ms: 0.0,
            ..Default::default()
        },
    );
    let q = "SELECT ?t (COUNT(*) AS ?n) { ?p ex:team ?t ; ex:age ?a } GROUP BY ?t";
    let mut last = None;
    for _ in 0..3 {
        let (progress, options) = watched();
        assert_eq!(drain(&mut open(&store, q, &options).unwrap()).unwrap(), 7);
        last = Some(progress.snapshot());
    }
    let s = last.unwrap();
    assert_eq!(s.nodes[0].rows, 7);
    assert_eq!(s.outcome, Some(Outcome::Ok));
    assert!(
        s.nodes[1..].iter().all(|n| n.self_ms == 0.0),
        "{:#?}",
        s.nodes
    );
}

#[test]
fn rows_far_over_the_estimate_are_marked() {
    let node = |estimate, rows| {
        let mut live = Live::default();
        let info = PlanInfo {
            estimated_rows: estimate,
            ..Default::default()
        };
        live.add(None, 0, &Bare(&info));
        live.counts(0, rows, true);
        live.nodes[0].over_estimate()
    };
    assert_eq!(node(10.0, 99), None);
    assert_eq!(node(10.0, 100), Some(10.0));
    assert_eq!(node(0.0, 12), Some(12.0));
    // the estimate of a view that hides data
    assert_eq!(node(-1.0, 1000), None);
}

#[test]
fn nested_pulls_are_charged_to_the_operator_on_top() {
    let mut live = Live::default();
    let info = PlanInfo::default();
    live.add(None, 0, &Bare(&info));
    live.add(Some(0), 0, &Bare(&info));
    let wall = Instant::now();
    let at = |ms: u64, cpu: u64, memory, spilled| Reading {
        wall: wall + Duration::from_millis(ms),
        thread: std::thread::current().id(),
        cpu: Some(Duration::from_millis(cpu)),
        memory,
        spilled,
    };
    live.charge(at(0, 0, 100, 0));
    live.active.push(0);
    live.charge(at(10, 5, 150, 0));
    live.active.push(1);
    // the child charges 1000 bytes, 400 of them for the batch that it hands up
    live.leave(1, at(40, 25, 1150, 7), Some(400));
    live.leave(0, at(45, 26, 1100, 7), None);
    let [parent, child] = &live.nodes[..] else {
        panic!("two nodes")
    };
    let ms = Duration::from_millis;
    assert_eq!((parent.own, child.own), (ms(15), ms(30)));
    assert_eq!((parent.cpu, child.cpu), (ms(6), ms(20)));
    assert_eq!((parent.memory, child.memory), (400, 600));
    assert_eq!((parent.memory_peak, child.memory_peak), (450, 1000));
    assert_eq!((parent.spilled, child.spilled), (0, 7));
    assert_eq!((parent.batches, child.batches), (0, 1));
    // the consumer's time until the next pull is no operator's
    live.charge(at(500, 26, 1100, 7));
    assert_eq!(live.nodes[0].own, ms(15));
}

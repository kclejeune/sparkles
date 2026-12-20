use super::*;
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::store::{Store, StoreOptions};

const ID: &str = LITERAL_NOT_IN_DATATYPE;

/// `count` integer literals under a range of non-negative integers, those at the
/// positions of `negative` negative.
fn store(count: usize, negative: &[usize]) -> Store {
    let mut ttl = String::from(
        "@prefix ex: <http://ex.org/> .
             @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
             @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
             ex:n rdfs:range xsd:nonNegativeInteger .\n",
    );
    for i in 0..count {
        let v = if negative.contains(&i) {
            -(i as i64) - 1
        } else {
            i as i64
        };
        ttl.push_str(&format!("ex:i{i} ex:n \"{v}\"^^xsd:integer .\n"));
    }
    let s = Store::in_memory(StoreOptions::default());
    s.load(&[Source::from_bytes(
        ttl.into_bytes(),
        RdfFormat::Turtle,
        None,
    )])
    .unwrap();
    s
}

fn run(s: &Store, limit: usize) -> (CheckStatus, usize, ReportStatus) {
    let r = diagnose(
        s.snapshot(),
        &DiagnoseOptions {
            checks: vec![ID.into()],
            limit,
            ..Default::default()
        },
    )
    .unwrap();
    let c = r.checks.iter().find(|c| c.id == ID).unwrap();
    (c.status, c.findings, r.status)
}

/// The ill-typed literals remembered for `g`.
fn remembered(g: &Arc<Generation>) -> usize {
    g.ill_typed_literals
        .lock()
        .as_ref()
        .map_or(0, |e| e.0.len())
}

/// Clears the test seams when it drops.
struct Seams;

impl Drop for Seams {
    fn drop(&mut self) {
        PAGE_TIMEOUT.with(|c| c.set(None));
        CANDIDATES_CAP.with(|c| c.set(None));
        AFTER_PAGE_HOOK.with(|h| *h.borrow_mut() = None);
        DELTA_CHUNK_HOOK.with(|h| *h.borrow_mut() = None);
    }
}

/// A deadline after the first page keeps the violations that page held, and the
/// check is truncated. A deadline before the first finding is a timeout.
#[test]
fn a_timeout_after_findings_truncates() {
    let _seams = Seams;
    // in candidate order (by subject name) the first page of 256 rows holds
    // i0, i100 and i200, and the later ones none
    let s = store(600, &[0, 100, 200]);
    assert_eq!(
        run(&s, 10),
        (CheckStatus::Violations, 3, ReportStatus::ViolationsFound)
    );
    PAGE_TIMEOUT.with(|c| c.set(Some(1)));
    assert_eq!(
        run(&s, 10),
        (CheckStatus::Truncated, 3, ReportStatus::ViolationsFound)
    );
    PAGE_TIMEOUT.with(|c| c.set(Some(0)));
    assert_eq!(
        run(&s, 10),
        (CheckStatus::Timeout, 0, ReportStatus::Incomplete)
    );
}

/// The check stops after the candidate cap and reports itself truncated, also
/// when it found nothing before.
#[test]
fn the_candidate_cap_truncates() {
    let _seams = Seams;
    // the only violation has the last name in candidate order ("i999")
    let s = store(1_200, &[999]);
    assert_eq!(
        run(&s, 10),
        (CheckStatus::Violations, 1, ReportStatus::ViolationsFound)
    );
    CANDIDATES_CAP.with(|c| c.set(Some(600)));
    assert_eq!(
        run(&s, 10),
        (CheckStatus::Truncated, 0, ReportStatus::Incomplete)
    );
}

/// The foci of the check's findings over `graphs`, sorted.
fn foci(s: &Store, graphs: &[&str]) -> Vec<String> {
    let r = diagnose(
        s.snapshot(),
        &DiagnoseOptions {
            checks: vec![ID.into()],
            graphs: graphs.iter().map(|g| g.to_string()).collect(),
            ..Default::default()
        },
    )
    .unwrap();
    let mut f: Vec<String> = r.findings.iter().map(|f| f.focus.to_string()).collect();
    f.sort();
    f
}

/// A store with `n` ill-typed `xsd:int` literals in the default graph, and one valid.
fn ill_typed_store(n: usize) -> Store {
    let xsd = "http://www.w3.org/2001/XMLSchema#";
    let s = Store::in_memory(StoreOptions::default());
    let mut nq = format!("<http://ex.org/k> <http://ex.org/v> \"7\"^^<{xsd}int> .\n");
    for i in 0..n {
        nq.push_str(&format!(
            "<http://ex.org/s{i}> <http://ex.org/v> \"bad{i}\"^^<{xsd}int> .\n"
        ));
    }
    s.load(&[Source::from_bytes(nq.into_bytes(), RdfFormat::NQuads, None)])
        .unwrap();
    s
}

/// P2-1 of the follow-up's review: the ill-typed literals remembered for a generation
/// stop at the candidate cap, so a dataset full of them does not pin them all, and
/// the check reports itself truncated.
#[test]
fn f16_ill_typed_memory_is_bounded() {
    let _seams = Seams;
    let s = ill_typed_store(20);
    CANDIDATES_CAP.with(|c| c.set(Some(5)));
    assert_eq!(
        run(&s, 100),
        (CheckStatus::Truncated, 5, ReportStatus::ViolationsFound)
    );
    let held = remembered(&s.snapshot().generation);
    assert!(held <= 6, "{held} ids remembered");
}

/// P3-3 of the follow-up's review: two first checks of one generation at once read its
/// base vocabulary once, the second waiting for the first.
#[test]
fn f16_concurrent_first_scans_share_one_read() {
    let s = ill_typed_store(3);
    let generation = s.snapshot().generation.clone();
    SCANNED.lock().unwrap().1 = Some(generation.uid);
    let want = (CheckStatus::Violations, 3, ReportStatus::ViolationsFound);
    std::thread::scope(|t| {
        let a = t.spawn(|| run(&s, 10));
        let b = t.spawn(|| run(&s, 10));
        assert_eq!(a.join().unwrap(), want);
        assert_eq!(b.join().unwrap(), want);
    });
    SCANNED.lock().unwrap().1 = None;
    assert_eq!(scans_of(&generation), 1);
}

/// P3-4 of the follow-up's review: the delta vocabulary is read in chunks, and its lock
/// is free between them, so a writer that adds a term waits for one chunk at most. The
/// hook adds a term on the reading thread, which would deadlock if the read still held
/// the lock.
#[test]
fn f16_delta_scan_releases_the_lock() {
    let xsd = "http://www.w3.org/2001/XMLSchema#";
    let s = ill_typed_store(0);
    let mut u = String::from("INSERT DATA {");
    for i in 0..5_000 {
        u.push_str(&format!(
            " <http://ex.org/d{i}> <http://ex.org/v> \"bad{i}\"^^<{xsd}int> ."
        ));
    }
    u.push('}');
    sparkles_core::sparql::update::update(&s, &u, &QueryOptions::default()).unwrap();
    assert!(s.snapshot().dvocab_len > 2 * DELTA_CHUNK);
    let (tx, rx) = std::sync::mpsc::channel();
    let snap = s.snapshot();
    std::thread::spawn(move || {
        let _seams = Seams;
        let ran = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let n = ran.clone();
        DELTA_CHUNK_HOOK.with(|h| {
            *h.borrow_mut() = Some(Box::new(move |g: &Generation| {
                let i = n.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let key = sparkles_core::id::iri_key(&format!("http://ex.org/w{i}"));
                g.dvocab.insert(&key).unwrap();
            }))
        });
        let r = diagnose(
            snap,
            &DiagnoseOptions {
                checks: vec![ID.into()],
                limit: 10,
                ..Default::default()
            },
        )
        .unwrap();
        let c = r.checks.iter().find(|c| c.id == ID).unwrap();
        let ran = ran.load(std::sync::atomic::Ordering::Relaxed) > 0;
        let _ = tx.send((c.status, c.findings, ran));
    });
    let Ok(got) = rx.recv_timeout(Duration::from_secs(60)) else {
        // the reading thread is stuck holding the lock, which dropping the store
        // would wait for
        std::mem::forget(s);
        panic!("the hook could not add a term while the delta vocabulary was read");
    };
    // the hook ran, on the reading thread
    assert_eq!(got, (CheckStatus::Truncated, 10, true));
}

/// The key of an ill-typed `xsd:int` literal.
fn ill_typed_literal_key(lex: &str) -> Vec<u8> {
    sparkles_core::id::term_key(&Term::Literal(Literal::new_typed_literal(lex, xsd::INT)))
}

/// P3-3 of the follow-up's re-review: the delta vocabulary is read up to the
/// snapshot's end, so ill-typed literals interned after it, by a later commit or by a
/// transaction in flight, are not counted for it.
#[test]
fn f16_delta_scan_stops_at_the_snapshot() {
    let s = ill_typed_store(0);
    let insert = |from: usize, n: usize| {
        let mut u = String::from("INSERT DATA {");
        for i in from..from + n {
            u.push_str(&format!(
                " <http://ex.org/d{i}> <http://ex.org/v> \"bad{i}\"^^<{}> .",
                xsd::INT.as_str()
            ));
        }
        u.push('}');
        sparkles_core::sparql::update::update(&s, &u, &QueryOptions::default()).unwrap();
    };
    insert(0, 3);
    let snap = s.snapshot();
    assert_eq!(ill_typed(&snap, 100, None).unwrap().delta.len(), 3);
    insert(3, 4);
    snap.generation
        .dvocab
        .insert(&ill_typed_literal_key("in flight"))
        .unwrap();
    assert_eq!(ill_typed(&snap, 100, None).unwrap().delta.len(), 3);
    // the snapshot of the later commit holds its literals, and the store hands it
    // out until the next commit
    assert_eq!(ill_typed(&s.snapshot(), 100, None).unwrap().delta.len(), 7);
}

/// P3-3 of the follow-up's re-review: a call whose deadline passes while another holds
/// the generation's list times out, and a list that stopped early serves a smaller
/// cap and is read again for a larger one.
#[test]
fn f16_ill_typed_list_waits_and_grows() {
    let s = ill_typed_store(5);
    // Only the base vocabulary participates in the generation's cached list.
    s.compact().unwrap();
    let snap = s.snapshot();
    let generation = snap.generation.clone();
    {
        let _held = generation.ill_typed_literals.lock();
        let soon = Instant::now() + Duration::from_millis(50);
        assert!(matches!(
            ill_typed(&snap, 10, Some(soon)),
            Err(Error::Timeout)
        ));
    }
    assert_eq!(scans_of(&generation), 0);
    // the list stops after 3, one past the cap
    assert_eq!(ill_typed(&snap, 2, None).unwrap().len(), 3);
    assert_eq!(remembered(&generation), 3);
    assert_eq!(scans_of(&generation), 1);
    // a smaller cap than the list is served from it
    assert_eq!(ill_typed(&snap, 1, None).unwrap().len(), 3);
    assert_eq!(scans_of(&generation), 1);
    // a larger one reads the vocabulary again, and the whole list serves any cap
    assert_eq!(ill_typed(&snap, 10, None).unwrap().len(), 5);
    assert_eq!(scans_of(&generation), 2);
    assert_eq!(ill_typed(&snap, 2, None).unwrap().len(), 5);
    assert_eq!(scans_of(&generation), 2);
}

#[test]
fn gate_asserted_evidence_recheck_propagates_chained_cancellation() {
    use sparkles_core::io::{RdfFormat, Source};
    use sparkles_core::store::{Store, StoreOptions};
    use std::sync::atomic::{AtomicBool, Ordering};

    let store = Store::in_memory(StoreOptions {
        union_default_graph: true,
        ..Default::default()
    });
    let dataset = format!(
        "<urn:asserted> {{
                 <urn:A> <http://www.w3.org/2002/07/owl#disjointWith> <urn:B> .
                 <urn:x> a <urn:A> .
             }}
             <{INFERRED_GRAPH}> {{ <urn:x> a <urn:B> . }}"
    );
    store
        .load(&[Source::from_bytes(
            dataset.into_bytes(),
            RdfFormat::TriG,
            None,
        )])
        .unwrap();
    let flag = Arc::new(AtomicBool::new(false));
    let query = QueryOptions {
        cancellation: Some(sparkles_core::task::Cancellation::from_flags(
            [flag.clone()],
        )),
        ..Default::default()
    };
    ASSERTED_QUERY_CANCEL.set(Some(flag.clone()));
    let result = diagnose_for_gate(
        store.snapshot(),
        &DiagnoseOptions {
            checks: vec!["disjoint-classes".into()],
            inferences: true,
            ..Default::default()
        },
        &query,
        None,
        None,
    );
    ASSERTED_QUERY_CANCEL.set(None);
    assert!(
        flag.load(Ordering::Relaxed),
        "the asserted evidence query must run"
    );
    assert!(matches!(
        result
            .err()
            .and_then(|error| error.downcast::<Error>().ok()),
        Some(Error::Cancelled)
    ));
}

#[test]
fn gate_asserted_union_admits_cold_graph_ids_before_trivial_query() {
    use sparkles_core::io::{RdfFormat, Source};
    use sparkles_core::store::{Store, StoreOptions};
    use std::fmt::Write;

    fn select(graph_count: usize) -> sparkles_core::Result<DecodedRows> {
        let store = Store::in_memory(StoreOptions {
            union_default_graph: true,
            ..Default::default()
        });
        // Stay in the delta so the refusal is from retained graph IDs, with
        // no index decoder workspace that could refuse earlier.
        let mut data = format!("<urn:s> <urn:p> <urn:o> <{INFERRED_GRAPH}> .\n");
        for n in 0..graph_count {
            writeln!(data, "<urn:s> <urn:p> <urn:o> <urn:g{n:05}> .").unwrap();
        }
        store
            .load_with(
                &[Source::from_bytes(
                    data.into_bytes(),
                    RdfFormat::NQuads,
                    None,
                )],
                sparkles_core::commit::CommitKind::Load,
                &sparkles_core::guard::WriteOptions {
                    graphs: Some(Arc::new(sparkles_core::access::GraphAccess::all())),
                    ..Default::default()
                },
            )
            .unwrap();
        let snap = store.snapshot();
        assert_eq!(snap.delta.inserts(), graph_count + 1);
        let query = QueryOptions {
            max_memory_bytes: Some(64 << 10),
            ..Default::default()
        };
        let run = Run {
            snap: &snap,
            check: &CHECKS[0],
            text: String::new(),
            deadline: None,
            inferences: true,
            graphs: &[],
            names: &Names::new(&BTreeMap::new()),
            typings: None,
            grant: None,
            access: None,
            cancel: None,
            max_memory: query.max_memory_bytes,
            gate_query: Some(&query),
            report_bytes: None,
            report_held: None,
            scratch_held: None,
        };
        run.select(
            "SELECT ?probe WHERE { BIND(1 AS ?probe) }",
            false,
            Vec::new(),
        )
    }
    assert_eq!(select(1).unwrap().len(), 1);
    assert!(matches!(
        select(16_384),
        Err(Error::BudgetExceeded(budget)) if budget.kind == sparkles_core::error::BudgetKind::Memory
    ));
}

/// An ill-typed literal that only the delta vocabulary holds is found in the named
/// graph that holds it, and only there.
#[test]
fn f16_delta_literal_in_a_named_graph() {
    let xsd = "http://www.w3.org/2001/XMLSchema#";
    let s = ill_typed_store(0);
    let u = format!(
        "INSERT DATA {{ GRAPH <http://ex.org/g> {{ <http://ex.org/e> <http://ex.org/v> \"no\"^^<{xsd}int> }} }}"
    );
    sparkles_core::sparql::update::update(&s, &u, &QueryOptions::default()).unwrap();
    assert_eq!(foci(&s, &["http://ex.org/g"]), ["<http://ex.org/e>"]);
    assert!(foci(&s, &[]).is_empty());
    assert!(foci(&s, &["default"]).is_empty());
}

/// F16 §8: the literals that are ill-typed for their own datatype come from a scan of
/// the vocabulary, which is read once per generation, and the delta vocabulary is
/// read each time. Only literals that the checked graphs hold are reported.
#[test]
fn f16_ill_typed_literals_come_from_the_vocabulary() {
    let xsd = "http://www.w3.org/2001/XMLSchema#";
    let s = Store::in_memory(StoreOptions::default());
    s.load(&[Source::from_bytes(
        format!(
            "<http://ex.org/a> <http://ex.org/v> \"x\"^^<{xsd}int> .
                 <http://ex.org/k> <http://ex.org/v> \"7\"^^<{xsd}int> .
                 <http://ex.org/b> <http://ex.org/v> \"y\"^^<{xsd}short> <http://ex.org/g> .\n"
        )
        .into_bytes(),
        RdfFormat::NQuads,
        None,
    )])
    .unwrap();
    let generation = s.snapshot().generation.clone();
    assert_eq!(foci(&s, &[]), ["<http://ex.org/a>"]);
    assert_eq!(foci(&s, &[]), ["<http://ex.org/a>"]);
    assert_eq!(foci(&s, &["http://ex.org/g"]), ["<http://ex.org/b>"]);
    assert_eq!(scans_of(&generation), 1);
    // a literal that no graph holds any more is not reported, and one the delta
    // vocabulary holds is
    let u = format!(
        "DELETE DATA {{ <http://ex.org/a> <http://ex.org/v> \"x\"^^<{xsd}int> }} ;
             INSERT DATA {{ <http://ex.org/c> <http://ex.org/v> \"300\"^^<{xsd}unsignedByte> }}"
    );
    sparkles_core::sparql::update::update(&s, &u, &QueryOptions::default()).unwrap();
    assert!(Arc::ptr_eq(&s.snapshot().generation, &generation));
    assert_eq!(foci(&s, &[]), ["<http://ex.org/c>"]);
    assert_eq!(scans_of(&generation), 1);
}

/// A store of `ttl` in Turtle, with the prefixes `ex:`, `owl:` and `xsd:`.
fn turtle(ttl: &str) -> Store {
    let s = Store::in_memory(StoreOptions::default());
    s.load(&[Source::from_bytes(
        format!(
            "@prefix ex: <http://ex.org/> .
             @prefix owl: <http://www.w3.org/2002/07/owl#> .
             @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
             {ttl}"
        )
        .into_bytes(),
        RdfFormat::Turtle,
        None,
    )])
    .unwrap();
    s
}

/// Two hexBinary forms of one value of 256 KiB each, whose comparison needs about
/// 2 MiB of scratch, and that scratch.
fn large_equal_literals() -> (Term, Term, u64) {
    let hex = "AB".repeat(128 << 10);
    let lit = |lex: String| Literal::new_typed_literal(lex, oxrdf::vocab::xsd::HEX_BINARY);
    let (a, b) = (lit(hex.to_lowercase()), lit(hex));
    let scratch =
        (crate::datavalue::canonical_scratch(&a) + crate::datavalue::canonical_scratch(&b)) as u64;
    (Term::Literal(a), Term::Literal(b), scratch)
}

/// Compares `a` and `b` as a gate under `query` does, against a row of a page that the
/// gate read, after `hold` adds a charge of its own to that page's query account.
fn gate_compare(
    query: &QueryOptions,
    a: &Term,
    b: &Term,
    hold: impl FnOnce(&Row) -> sparkles_core::Result<Box<dyn std::any::Any>>,
) -> sparkles_core::Result<Option<bool>> {
    let s = turtle("ex:a ex:p 1 .");
    let snap = s.snapshot();
    let scratch = crate::budget::Budget::with_parent(
        query
            .max_memory_bytes
            .map(|m| m.min(usize::MAX as u64) as usize),
        query.pool.as_ref().map(|p| p.work_parent()),
    );
    let scratch = std::cell::RefCell::new(crate::budget::Held::new(&scratch));
    let run = Run {
        snap: &snap,
        check: CHECKS
            .iter()
            .find(|c| c.id == "negative-property-assertion")
            .unwrap(),
        text: String::new(),
        deadline: None,
        inferences: false,
        graphs: &[],
        names: &Names::new(&BTreeMap::new()),
        typings: None,
        grant: None,
        access: None,
        cancel: None,
        max_memory: query.max_memory_bytes,
        gate_query: Some(query),
        report_bytes: None,
        report_held: None,
        scratch_held: Some(&scratch),
    };
    let row = run
        .select("SELECT ?x WHERE { ?x ?p ?o }", false, Vec::new())?
        .into_iter()
        .next()
        .unwrap();
    let _held = hold(&row)?;
    run.same_value(&row, a, b)
}

/// The page of candidates that a gate reads and the scratch of the literals it compares
/// share the gate's one memory limit: each fits under the limit alone, but a page whose
/// live bytes leave less than the scratch is refused the comparison with a budget
/// error, although the scratch alone fits the gate's scratch budget.
#[test]
fn gate_page_and_scratch_share_one_memory_limit() {
    let (a, b, scratch) = large_equal_literals();
    let limit = 2 * scratch;
    let query = QueryOptions {
        max_memory_bytes: Some(limit),
        ..Default::default()
    };
    let none = |_: &Row| Ok(Box::new(()) as Box<dyn std::any::Any>);
    assert_eq!(gate_compare(&query, &a, &b, none).unwrap(), Some(true));
    // a page that holds more than the limit less the scratch leaves no room for it
    let page = |row: &Row| {
        let held = row.result.output_budget().reserve(limit - scratch / 2)?;
        Ok(Box::new(held) as Box<dyn std::any::Any>)
    };
    assert!(matches!(
        gate_compare(&query, &a, &b, page),
        Err(Error::BudgetExceeded(budget)) if budget.kind == sparkles_core::error::BudgetKind::Memory
    ));
}

/// A gate charges the scratch of the canonical literals it compares to its memory
/// pool, apart from the retained report, and a refused charge fails the comparison
/// with a budget error. The pool has room for the scratch until other work takes what
/// is left of it once the page is read.
#[test]
fn gate_charges_canonical_literal_scratch() {
    let (a, b, scratch) = large_equal_literals();
    let pool = sparkles_core::sparql::pool::QueryPool::new(64 << 20);
    let query = QueryOptions {
        pool: Some(pool.clone()),
        ..Default::default()
    };
    let none = |_: &Row| Ok(Box::new(()) as Box<dyn std::any::Any>);
    assert_eq!(gate_compare(&query, &a, &b, none).unwrap(), Some(true));
    assert_eq!(pool.granted(), 0);
    let occupy = |_: &Row| {
        let free = pool.capacity() - pool.granted();
        assert!(free > scratch);
        Ok(Box::new(pool.try_grant(free).unwrap()) as Box<dyn std::any::Any>)
    };
    assert!(matches!(
        gate_compare(&query, &a, &b, occupy),
        Err(Error::BudgetExceeded(_))
    ));
    assert_eq!(pool.granted(), 0);
}

/// A deadline that passes while the candidates of a page are compared stops the check
/// at the comparison's own checkpoint, before the conflict on the page is reported, so
/// a report never says that it is complete when it did not compare every candidate.
/// Without the inferences nothing else after the page checks the deadline before the
/// finding is kept, so a later checkpoint would report the finding as truncated.
#[test]
fn a_deadline_during_comparison_is_a_timeout() {
    let _seams = Seams;
    let s = turtle(
        "ex:n owl:sourceIndividual ex:a ; owl:assertionProperty ex:p ; owl:targetValue 1 .
         ex:a ex:p \"01\"^^xsd:int .",
    );
    let run = || {
        diagnose(
            s.snapshot(),
            &DiagnoseOptions {
                checks: vec!["negative-property-assertion".into()],
                inferences: false,
                timeout: Some(Duration::from_secs(2)),
                ..Default::default()
            },
        )
        .unwrap()
    };
    let r = run();
    assert_eq!(r.status, ReportStatus::ViolationsFound);
    assert_eq!(r.findings.len(), 1);
    sleep_past_deadline_after_page();
    let r = run();
    assert_eq!(r.checks[0].status, CheckStatus::Timeout);
    assert!(r.findings.is_empty());
    assert_eq!(r.status, ReportStatus::Incomplete);
}

/// A deadline that passes after the last page is read, when the page holds no
/// candidate to compare, stops the check at the checkpoint after the last page, so
/// an empty last page does not make the check complete.
#[test]
fn a_deadline_after_an_empty_last_page_is_a_timeout() {
    let _seams = Seams;
    let s =
        turtle("ex:n owl:sourceIndividual ex:a ; owl:assertionProperty ex:p ; owl:targetValue 1 .");
    let run = || {
        diagnose(
            s.snapshot(),
            &DiagnoseOptions {
                checks: vec!["negative-property-assertion".into()],
                inferences: false,
                timeout: Some(Duration::from_secs(2)),
                ..Default::default()
            },
        )
        .unwrap()
    };
    let r = run();
    assert_eq!(r.status, ReportStatus::NoneFound);
    sleep_past_deadline_after_page();
    let r = run();
    assert_eq!(r.checks[0].status, CheckStatus::Timeout);
    assert_eq!(r.status, ReportStatus::Incomplete);
}

/// Makes each page of candidates wait for the deadline once it is read.
fn sleep_past_deadline_after_page() {
    AFTER_PAGE_HOOK.with(|h| {
        *h.borrow_mut() = Some(Box::new(|deadline| {
            if let Some(d) = deadline {
                std::thread::sleep(d.saturating_duration_since(Instant::now()));
            }
        }))
    });
}

/// The sort key of a term distinguishes every term that the N-Triples form of the
/// finding key distinguishes: literals that differ only in their base direction, and
/// triple terms, nested ones included, which have a key of their own.
#[test]
fn term_keys_distinguish_every_term() {
    let s = turtle("");
    let terms = [
        "\"text\"@en--ltr",
        "\"text\"@en--rtl",
        "\"text\"@en",
        "\"text\"",
        "\"text\"^^<http://ex.org/t>",
        "\"a\\\"b\"",
        "<http://ex.org/a>",
        "<<( <http://ex.org/s> <http://ex.org/p> \"text\"@en--ltr )>>",
        "<<( <http://ex.org/s> <http://ex.org/p> \"text\"@en--rtl )>>",
        "<<( <http://ex.org/s> <http://ex.org/p> <http://ex.org/o> )>>",
        "<<( <http://ex.org/s> <http://ex.org/p> \
         <<( <http://ex.org/s> <http://ex.org/p> <http://ex.org/o> )>> )>>",
        "<<( <http://ex.org/s> <http://ex.org/p> \
         <<( <http://ex.org/s> <http://ex.org/p> <http://ex.org/o2> )>> )>>",
    ];
    let text = format!(
        "SELECT ?t ({} AS ?k) WHERE {{ VALUES ?t {{ {} }} }}",
        term_key("?t"),
        terms.join(" ")
    );
    let r = sparkles_core::sparql::query(s.snapshot(), &text, &QueryOptions::default())
        .unwrap_or_else(|e| panic!("{e:#}"));
    let rows = r.rows().unwrap();
    assert_eq!(rows.len(), terms.len());
    let mut keys = HashSet::new();
    for i in 0..rows.len() {
        let row = rows.row(i).unwrap();
        let (t, k) = (&row.values()[0], &row.values()[1]);
        let Some(Term::Literal(k)) = k else {
            panic!("no key for {t:?}")
        };
        assert!(
            keys.insert(k.value().to_string()),
            "{t:?} shares its key {k}"
        );
    }
}

#[test]
fn one_cursor_batches_exact_assertion_probes_across_pages() {
    let _seams = Seams;
    CURSORS.set(0);
    ASSERTION_BATCHES.set(0);
    let s = store(600, &(0..600).step_by(10).collect::<Vec<_>>());
    let update = format!(
        "INSERT DATA {{ GRAPH <{INFERRED_GRAPH}> {{
        <http://ex.org/only> <http://ex.org/n> -3
    }} }}"
    );
    sparkles_core::sparql::update::update(&s, &update, &QueryOptions::default()).unwrap();
    let r = diagnose(
        s.snapshot(),
        &DiagnoseOptions {
            checks: vec![ID.into()],
            limit: 100,
            inferences: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        r.checks[0].status,
        CheckStatus::Violations,
        "{:?}",
        r.checks
    );
    assert_eq!(r.findings.len(), 61);
    assert_eq!(CURSORS.get(), 1);
    assert!(
        (2..=6).contains(&ASSERTION_BATCHES.get()),
        "{}",
        ASSERTION_BATCHES.get()
    );
    for f in r.findings {
        assert_eq!(
            f.basis == Basis::UsesInferences,
            f.focus.to_string() == "<http://ex.org/only>"
        );
    }
}

#[test]
fn exact_candidate_cap_does_not_read_a_violation_from_the_rest_of_a_page() {
    let _seams = Seams;
    let s = store(5, &[3]);
    CANDIDATES_CAP.set(Some(3));
    assert_eq!(
        run(&s, 10),
        (CheckStatus::Truncated, 0, ReportStatus::Incomplete)
    );
    CANDIDATES_CAP.set(Some(4));
    assert_eq!(
        run(&s, 10),
        (CheckStatus::Truncated, 1, ReportStatus::ViolationsFound)
    );
}

#[test]
fn negative_assertion_with_first_matching_value_beyond_a_page_is_reported_once() {
    let _seams = Seams;
    let mut ttl = String::from(
        "_:axiom owl:sourceIndividual ex:a ; owl:assertionProperty ex:p ; owl:targetValue 999 .\n",
    );
    for i in 0..400 {
        ttl.push_str(&format!("ex:a ex:p {i} .\n"));
    }
    ttl.push_str("ex:a ex:p \"999.0\"^^xsd:decimal, \"999.00\"^^xsd:decimal .");
    let s = turtle(&ttl);
    let check = || {
        diagnose(
            s.snapshot(),
            &DiagnoseOptions {
                checks: vec!["negative-property-assertion".into()],
                limit: 1,
                inferences: true,
                ..Default::default()
            },
        )
        .unwrap()
    };
    CANDIDATES_CAP.set(Some(256));
    let limited = check();
    assert_eq!(limited.checks[0].status, CheckStatus::Truncated);
    assert!(limited.findings.is_empty());
    CANDIDATES_CAP.set(None);
    let r = check();
    assert_eq!(
        r.checks[0].status,
        CheckStatus::Violations,
        "{:?}",
        r.checks
    );
    assert_eq!(r.findings.len(), 1);
    assert_eq!(r.findings[0].basis, Basis::Asserted);
}

#[test]
fn functional_assertion_probe_does_not_rebuild_the_candidate_pairs() {
    use std::sync::atomic::{AtomicU64, Ordering};

    let _seams = Seams;
    let values = (0..128)
        .map(|i| i.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let s = turtle(&format!(
        "ex:p a owl:FunctionalProperty . _:focus ex:p {values} ."
    ));
    let work = Arc::new(AtomicU64::new(0));
    let at_page = Arc::new(AtomicU64::new(0));
    // The ordered candidate query visits the pairs once. Measure only the
    // asserted recheck that follows its first page, using the gate's counter.
    AFTER_PAGE_HOOK.set(Some(Box::new({
        let work = work.clone();
        let at_page = at_page.clone();
        move |_| {
            at_page.store(work.load(Ordering::Relaxed), Ordering::Relaxed);
        }
    })));
    ASSERTION_BATCHES.set(0);
    let result = diagnose_for_gate(
        s.snapshot(),
        &DiagnoseOptions {
            checks: vec!["functional-literal-conflict".into()],
            limit: 1,
            inferences: true,
            ..Default::default()
        },
        &QueryOptions {
            max_memory_bytes: Some(32 << 20),
            max_rows_produced: Some(1_000_000),
            work: Some(work.clone()),
            ..Default::default()
        },
        None,
        None,
    )
    .unwrap();
    assert_eq!(result.checks[0].status, CheckStatus::Truncated);
    assert_eq!(result.findings.len(), 1);
    assert!(result.findings[0].focus.is_blank_node());
    assert_eq!(result.findings[0].basis, Basis::Asserted);
    assert_eq!(ASSERTION_BATCHES.get(), 1);
    let initial = at_page.load(Ordering::Relaxed);
    assert!(initial > 0);
    let extra = work.load(Ordering::Relaxed) - initial;
    assert!(
        extra < 128,
        "one bound recheck produced {extra} intermediate rows"
    );
}

#[test]
fn staged_findings_charge_evidence_until_discarded() {
    let s = turtle("ex:p a owl:FunctionalProperty . ex:a ex:p 1, 2 .");
    let snap = s.snapshot();
    let check = CHECKS
        .iter()
        .find(|c| c.id == "functional-literal-conflict")
        .unwrap();
    let run = Run {
        snap: &snap,
        check,
        text: check.query.into(),
        deadline: None,
        inferences: true,
        graphs: &[],
        names: &Names::new(&BTreeMap::new()),
        typings: None,
        grant: None,
        access: None,
        cancel: None,
        max_memory: Some(4 << 20),
        gate_query: None,
        report_bytes: None,
        report_held: None,
        scratch_held: None,
    };
    let rows = run.select(&run.text, true, Vec::new()).unwrap();
    let owner = rows.result.clone();
    let row = rows.into_iter().next().unwrap();
    let before = owner.live_memory_bytes();
    let mut ready = Vec::new();
    run.finish_group(
        (run.key(&row).unwrap(), vec![row]),
        &mut HashSet::new(),
        &mut ready,
    )
    .unwrap();
    let charge = ready[0].finding.retained_bytes();
    assert!(owner.live_memory_bytes() >= before + charge);
    assert!(run.flush_groups(0, &mut Vec::new(), &mut ready).unwrap());
    assert!(owner.live_memory_bytes() <= before);
}

#[test]
fn diagnostic_rows_reject_missing_vocabulary_keys() {
    use sparkles_core::id::Id;
    let snap = store(1, &[]).snapshot();
    for id in [
        Id::new(sparkles_core::id::Tag::Vocab, 999_999),
        Id::delta(999_999),
        Id::local(9),
    ] {
        assert!(ill_typed_literals(&snap, &[id]).is_err());
    }
}

//! Application DESCRIBE handlers: the callback boundary, the query's controls around it
//! and the memory its queries hold.

use super::*;
use crate::io::Source as LoadSource;
use crate::sparql::pool::QueryPool;
use crate::sparql::{CursorOptions, QueryExecution, QueryOptions, query, query_cursor};
use crate::store::{Store, StoreOptions};
use crate::stored::Viewer;
use oxrdfio::RdfFormat;
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

const COPY: &str = "CONSTRUCT { ?resource <urn:copy> ?o } WHERE { ?resource <urn:p> ?o }";
const DESCRIBE: &str = "DESCRIBE ?s WHERE { ?s <urn:p> ?o }";

type Answer = std::result::Result<String, ScalarError>;

fn store() -> Store {
    let store = Store::in_memory(StoreOptions::default());
    store
        .load(&[LoadSource::from_bytes(
            b"<urn:a> <urn:p> 1 . <urn:b> <urn:p> 2 . <urn:c> <urn:p> 3 .".to_vec(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    store
}

fn options(
    callback: impl Fn(&ScalarContext<'_>, &Term) -> Answer + Send + Sync + 'static,
) -> QueryOptions {
    let handler = CallbackHandler::new("test", Vec::new(), callback).unwrap();
    let mut opts = QueryOptions::default();
    opts.describe.mode = handler.mode();
    opts.describe_handler = Some(Arc::new(handler));
    opts
}

fn eager(store: &Store, q: &str, opts: &QueryOptions) -> Result<BTreeSet<String>> {
    let result = query(store.snapshot(), q, opts)?;
    Ok(result.triples().iter().map(ToString::to_string).collect())
}

fn streamed(store: &Store, q: &str, opts: &QueryOptions) -> Result<BTreeSet<String>> {
    let cursor = CursorOptions {
        batch_rows: 1,
        ..Default::default()
    };
    let QueryExecution::Graph(mut cursor) = query_cursor(store.snapshot(), q, opts, &cursor)?
    else {
        panic!("expected a graph cursor");
    };
    let mut out = BTreeSet::new();
    while let Some(batch) = cursor.next_batch()? {
        for quad in batch.quads() {
            let triple = Triple::new(
                quad.subject.clone(),
                quad.predicate.clone(),
                quad.object.clone(),
            );
            out.insert(triple.to_string());
        }
    }
    Ok(out)
}

/// The error of `q` on both execution paths, each under a pool that must end up empty.
fn both_fail(store: &Store, opts: &QueryOptions, check: impl Fn(&Error) -> bool) {
    for run in [eager, streamed] {
        let pool = QueryPool::new(64 << 20);
        let opts = QueryOptions {
            pool: Some(pool.clone()),
            ..opts.clone()
        };
        let error = run(store, DESCRIBE, &opts).expect_err("the callback's failure");
        assert!(check(&error), "{error:?}");
        assert_eq!(pool.granted(), 0, "{error:?}");
    }
}

fn says(text: &'static str) -> impl Fn(&Error) -> bool {
    move |e| e.to_string().contains(text)
}

#[test]
fn a_callback_chooses_a_query_for_each_resource() {
    let store = store();
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let opts = options(move |context, resource| {
        context.check()?;
        let _buffer = context.charge(1024)?;
        seen.fetch_add(1, Ordering::Relaxed);
        Ok(match resource {
            Term::NamedNode(n) if n.as_str() == "urn:b" => {
                "CONSTRUCT { ?resource a <urn:B> } WHERE {}".to_owned()
            }
            Term::NamedNode(n) if n.as_str() == "urn:c" => "CONSTRUCT {} WHERE {}".to_owned(),
            _ => COPY.to_owned(),
        })
    });
    let got = eager(&store, DESCRIBE, &opts).unwrap();
    assert_eq!(calls.load(Ordering::Relaxed), 3, "one call per resource");
    assert_eq!(got.len(), 2, "{got:?}");
    let has = |s: &str, o: &str| got.iter().any(|t| t.contains(s) && t.contains(o));
    assert!(has("urn:a", "urn:copy") && has("urn:b", "urn:B"), "{got:?}");
    assert_eq!(streamed(&store, DESCRIBE, &opts).unwrap(), got);
    // A repeated query asks the callback again, as its answer may have changed.
    eager(&store, DESCRIBE, &opts).unwrap();
    assert_eq!(calls.load(Ordering::Relaxed), 9);
    // Another mode leaves the handler alone.
    let mut other = opts.clone();
    other.describe.mode = DescribeMode::Cbd;
    assert_eq!(eager(&store, DESCRIBE, &other).unwrap().len(), 3);
    assert_eq!(calls.load(Ordering::Relaxed), 9);
}

#[test]
fn a_failing_callback_fails_the_query() {
    let store = store();
    both_fail(
        &store,
        &options(|_, _| Err(ScalarError::Execution("no handler here".into()))),
        says("no handler here"),
    );
    both_fail(
        &store,
        &options(|_, _| Err(ScalarError::Expression)),
        says("expression error"),
    );
    both_fail(
        &store,
        &options(|_, _| Ok("CONSTRUCT { broken".into())),
        |e| !matches!(e, Error::Cancelled | Error::Timeout),
    );
    // Only a local, deterministic CONSTRUCT is a description.
    for text in [
        "SELECT * { ?s ?p ?o }",
        "CONSTRUCT { ?resource <urn:r> ?r } WHERE { BIND(RAND() AS ?r) }",
        "CONSTRUCT { ?s ?p ?o } FROM <urn:g> WHERE { ?s ?p ?o }",
        "CONSTRUCT { ?s ?p ?o } WHERE { SERVICE <http://example.org/> { ?s ?p ?o } }",
    ] {
        both_fail(
            &store,
            &options(move |_, _| Ok(text.into())),
            says("requires a local, deterministic CONSTRUCT"),
        );
    }
    both_fail(
        &store,
        &options(|_, _| Ok(format!("{COPY} #{}", "x".repeat(MAX_BATCH_BYTES as usize)))),
        says("longer than"),
    );
}

#[test]
fn a_panicking_callback_fails_the_query_and_not_the_process() {
    /// A payload whose own destructor panics must not unwind out of the engine.
    struct Payload;
    impl Drop for Payload {
        fn drop(&mut self) {
            panic!("the payload's destructor")
        }
    }
    let store = store();
    both_fail(
        &store,
        &options(|_, _| std::panic::resume_unwind(Box::new(Payload))),
        says("panicked"),
    );
    // The thread's callback stack is balanced again: the store answers.
    let ok = options(|_, _| Ok(COPY.into()));
    assert_eq!(eager(&store, DESCRIBE, &ok).unwrap().len(), 3);
}

#[test]
fn cancellation_and_the_deadline_win_over_the_callbacks_answer() {
    let store = store();
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    let mut opts = options(move |context, _| {
        flag.store(true, Ordering::Relaxed);
        // The callback swallows what the check says.
        assert!(matches!(context.check(), Err(ScalarError::Cancelled)));
        Ok(COPY.into())
    });
    opts.cancel = Some(cancel.clone());
    for run in [eager, streamed] {
        cancel.store(false, Ordering::Relaxed);
        assert!(matches!(
            run(&store, DESCRIBE, &opts),
            Err(Error::Cancelled)
        ));
    }
    let mut opts = options(|_, _| {
        std::thread::sleep(Duration::from_millis(1500));
        Err(ScalarError::Execution("late".into()))
    });
    opts.timeout = Some(Duration::from_secs(1));
    both_fail(&store, &opts, |e| matches!(e, Error::Timeout));
}

#[test]
fn a_callback_may_not_reach_the_dataset_it_describes() {
    let store = Arc::new(store());
    // The refusal is final although the callback returns a usable query, both for a query
    // on a snapshot it held before and for an operation that can only unwind.
    let held = store.snapshot();
    let opts = options(move |_, _| {
        assert!(query(held.clone(), "ASK {}", &Default::default()).is_err());
        Ok(COPY.into())
    });
    both_fail(&store, &opts, says("nested operation"));
    let inner = store.clone();
    let opts = options(move |_, _| {
        let read = std::panic::AssertUnwindSafe(|| drop(inner.snapshot()));
        assert!(std::panic::catch_unwind(read).is_err());
        Ok(COPY.into())
    });
    both_fail(&store, &opts, says("nested operation"));
    // Another dataset is not this one, and its answer may shape the description.
    let other = self::store();
    let opts = options(move |_, _| {
        let ask = "ASK { <urn:a> ?p ?o }";
        let ask = query(other.snapshot(), ask, &Default::default())?;
        assert!(ask.boolean);
        Ok(COPY.into())
    });
    assert_eq!(eager(&store, DESCRIBE, &opts).unwrap().len(), 3);
}

#[test]
fn a_callback_works_within_the_querys_memory() {
    let store = store();
    let over = |e: &Error| matches!(e, Error::BudgetExceeded(_));
    // The refusal is final although the callback ignores it.
    let mut opts = options(|context, _| {
        assert!(context.charge(1 << 30).is_err());
        Ok(COPY.into())
    });
    opts.max_memory_bytes = Some(16 << 20);
    both_fail(&store, &opts, over);
    // The text a callback returns is admitted before it is parsed.
    let mut opts = options(|_, _| Ok(format!("{COPY} #{}", "x".repeat(900_000))));
    opts.max_memory_bytes = Some(16 << 20);
    both_fail(&store, &opts, over);
}

#[test]
fn a_prepared_query_holds_its_algebra_and_returns_it() {
    let store = store();
    let ctx = Ctx::new(store.snapshot());
    let baseline = ctx.live_bytes();
    let parse = |q: &str| Arc::new(crate::sparql::parse_query(q, None, &[]).unwrap());
    let small = Prepared::new(&ctx, parse(COPY)).unwrap();
    let held = ctx.live_bytes() - baseline;
    assert!(held >= size_of::<spargebra::Query>() as u64);
    drop(small);
    assert_eq!(ctx.live_bytes(), baseline);
    let triple = |i| format!("?resource <urn:p> ?o{i} . ");
    let body: String = (0..100).map(triple).collect();
    let large = Prepared::new(
        &ctx,
        parse(&format!("CONSTRUCT {{ {body} }} WHERE {{ {body} }}")),
    )
    .unwrap();
    assert!(ctx.live_bytes() - baseline > 10 * held);
    drop(large);
    assert_eq!(ctx.live_bytes(), baseline);
    assert!(Prepared::new(&ctx, parse("ASK {}")).is_err());
    assert_eq!(ctx.live_bytes(), baseline);
}

/// The stack of a DESCRIBE is sized for its own shallow plan, and the handler's query
/// asks for the stack of its deeper one.
#[test]
fn a_deep_callback_query_gets_the_stack_it_needs() {
    let levels = 60;
    let binds: String = (0..levels)
        .map(|i| format!("OPTIONAL {{ BIND({i} AS ?a{i}) }} "))
        .collect();
    let text = format!(
        "CONSTRUCT {{ ?resource <urn:last> ?a{} }} WHERE {{ {binds} }}",
        levels - 1
    );
    std::thread::Builder::new()
        .stack_size(2 << 20)
        .spawn(move || {
            let store = store();
            let opts = options(move |_, _| Ok(text.clone()));
            let got = eager(&store, "DESCRIBE <urn:a>", &opts).unwrap();
            assert_eq!(got.len(), 1, "{got:?}");
            assert_eq!(streamed(&store, "DESCRIBE <urn:a>", &opts).unwrap(), got);
        })
        .unwrap()
        .join()
        .unwrap();
}

/// Every refusal of a callback's result aborts the write transaction around the query,
/// also when the application drops the query's error and commits.
#[test]
fn a_refused_callback_result_aborts_the_enclosing_transaction() {
    let store = store();
    let texts = [
        "SELECT * { ?s ?p ?o }".to_string(),
        "CONSTRUCT { broken".to_string(),
        "CONSTRUCT { ?resource <urn:r> ?r } WHERE { BIND(RAND() AS ?r) }".to_string(),
        // The memory of the text's algebra is refused.
        format!("{COPY} #{}", "x".repeat(900_000)),
    ];
    for text in texts {
        let mut txn = store.write();
        let mut term = |iri: &str| {
            let iri = oxrdf::NamedNode::new_unchecked(iri);
            txn.intern(&iri.into()).unwrap()
        };
        let (s, p) = (term("urn:pending"), term("urn:p"));
        txn.insert([s, p, s, Id::DEFAULT_GRAPH]).unwrap();
        let shown = text[..40.min(text.len())].to_owned();
        let mut opts = options(move |_, _| Ok(text.clone()));
        opts.max_memory_bytes = Some(16 << 20);
        let refused = query(Arc::new(txn.view()), DESCRIBE, &opts);
        assert!(refused.is_err(), "{shown}");
        assert!(txn.commit().is_err(), "{shown}");
        assert_eq!(store.snapshot().len(), 3, "{shown}");
    }
    // A good answer leaves the transaction alone.
    let txn = store.write();
    let opts = options(|_, _| Ok(COPY.into()));
    query(Arc::new(txn.view()), DESCRIBE, &opts).unwrap();
    txn.commit().unwrap();
}

/// A valid query that fails while it runs is a failure of the callback too, on both
/// execution paths.
#[test]
fn a_callback_query_over_its_budget_aborts_the_enclosing_transaction() {
    // Five independent patterns over four triples make 1024 rows.
    const WIDE: &str = "CONSTRUCT { ?a <urn:x> ?b . ?c <urn:x> ?d . ?e <urn:x> ?resource } \
        WHERE { ?a <urn:p> ?v . ?b <urn:p> ?w . ?c <urn:p> ?x . ?d <urn:p> ?y . ?e <urn:p> ?z }";
    let store = store();
    for (text, stream) in [(WIDE, false), (WIDE, true), (COPY, false), (COPY, true)] {
        let mut txn = store.write();
        let mut term = |iri: &str| {
            let iri = oxrdf::NamedNode::new_unchecked(iri);
            txn.intern(&iri.into()).unwrap()
        };
        let (s, p) = (term("urn:pending"), term("urn:p"));
        txn.insert([s, p, s, Id::DEFAULT_GRAPH]).unwrap();
        let mut opts = options(move |_, _| Ok(text.into()));
        opts.max_rows_produced = Some(1000);
        let view = Arc::new(txn.view());
        let result = if stream {
            let drain = || -> Result<()> {
                let execution = query_cursor(view, DESCRIBE, &opts, &Default::default())?;
                let QueryExecution::Graph(mut cursor) = execution else {
                    panic!("expected a graph cursor");
                };
                while cursor.next_batch()?.is_some() {}
                Ok(())
            };
            drain()
        } else {
            query(view, DESCRIBE, &opts).map(drop)
        };
        if text == COPY {
            // The same budget is enough for a small query, and the transaction commits.
            result.unwrap();
            txn.commit().unwrap();
            assert_eq!(store.snapshot().len(), 4, "stream: {stream}");
            continue;
        }
        let error = result.expect_err("the budget");
        let Error::BudgetExceeded(budget) = &error else {
            panic!("{error:?}");
        };
        assert_eq!(budget.kind, BudgetKind::RowsProduced);
        assert!(txn.commit().is_err(), "stream: {stream}");
        assert_eq!(store.snapshot().len(), 3, "stream: {stream}");
    }
}

/// The query's context knows the extensions of its own pattern only, so a handler's query
/// that calls one is refused before it runs.
#[test]
fn a_callback_query_may_not_call_a_registered_extension() {
    use crate::sparql::extensions::{
        ExtensionRegistry, ScalarDescriptor, ScalarFunction, ScalarResult,
    };
    struct Counts(Arc<AtomicUsize>);
    impl ScalarFunction for Counts {
        fn call(&self, _: &ScalarContext<'_>, _: &[Term]) -> ScalarResult {
            self.0.fetch_add(1, Ordering::Relaxed);
            Err(ScalarError::Execution("fatal".into()))
        }
    }
    let store = store();
    let calls = Arc::new(AtomicUsize::new(0));
    let mut registry = ExtensionRegistry::builder();
    registry
        .register_scalar(ScalarDescriptor::new("urn:scalar", 0..=1, Counts(calls.clone())).unwrap())
        .unwrap();
    let registry = registry.build();
    for body in [
        "?resource <urn:p> ?o BIND(<urn:scalar>(?o) AS ?x)",
        "?resource <urn:p> ?o FILTER EXISTS { ?s ?p ?o FILTER(<urn:scalar>(?o)) }",
    ] {
        let text = format!("CONSTRUCT {{ ?resource <urn:copy> ?o }} WHERE {{ {body} }}");
        let mut opts = options(move |_, _| Ok(text.clone()));
        opts.extensions = Some(registry.clone());
        both_fail(&store, &opts, says("cannot call a registered extension"));
    }
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    // The registry itself is no obstacle.
    let mut opts = options(|_, _| Ok(COPY.into()));
    opts.extensions = Some(registry);
    assert_eq!(eager(&store, DESCRIBE, &opts).unwrap().len(), 3);
}

/// The lookup of a stored query is not a handler, so an application's handler always runs
/// inside the callback boundary, and it takes the place of the stored query.
#[test]
fn an_applications_handler_replaces_the_stored_query() {
    let store = store();
    let catalog = Catalog::open(None).unwrap();
    let definition = serde_json::from_value(serde_json::json!({
        "query": "CONSTRUCT { ?resource <urn:stored> ?o } WHERE { ?resource <urn:p> ?o }",
        "parameters": { "resource": { "type": "term" } },
    }))
    .unwrap();
    catalog
        .put("test", definition, Default::default(), Viewer::TRUSTED)
        .unwrap();
    let mut opts = QueryOptions {
        stored_describe: Some(StoredDescribe::new("query:test".into(), Arc::new(catalog))),
        ..Default::default()
    };
    opts.describe.mode = DescribeMode::parse("query:test").unwrap();
    let got = eager(&store, DESCRIBE, &opts).unwrap();
    assert!(got.iter().all(|t| t.contains("urn:stored")), "{got:?}");
    assert_eq!(streamed(&store, DESCRIBE, &opts).unwrap(), got);
    let given = "CONSTRUCT { ?resource <urn:given> 1 } WHERE {}";
    let given = crate::sparql::parse_query(given, None, &[]).unwrap();
    let given = StoredHandler::new("query:test".into(), given).unwrap();
    opts.describe_handler = Some(Arc::new(given));
    let got = eager(&store, DESCRIBE, &opts).unwrap();
    assert_eq!(got.len(), 3);
    assert!(got.iter().all(|t| t.contains("urn:given")), "{got:?}");
    assert_eq!(streamed(&store, DESCRIBE, &opts).unwrap(), got);
}

#[test]
fn a_callbacks_input_has_a_byte_ceiling() {
    let ctx = Ctx::new(store().snapshot());
    let resource = |len: usize| {
        let iri = oxrdf::NamedNode::new_unchecked(format!("urn:{}", "x".repeat(len)));
        ctx.try_intern_term(&iri.into()).unwrap()
    };
    let credit = ctx.charge(0).unwrap();
    assert!(
        handler_input(&ctx, resource(1000), &credit)
            .unwrap()
            .is_some()
    );
    let error = handler_input(&ctx, resource(MAX_BATCH_BYTES as usize), &credit).unwrap_err();
    assert!(error.to_string().contains("byte ceiling"), "{error}");
}

#[test]
fn the_names_of_a_callbacks_variables_stay_charged() {
    let ctx = Ctx::new(store().snapshot());
    ctx.var("resource");
    let before = ctx.live_bytes();
    for i in 1..=3u64 {
        let first = ctx.nvars();
        ctx.var(&format!("{i}{}", "x".repeat(10_000)));
        ctx.retain_var_names(first, ctx.charge(50_000).unwrap())
            .unwrap();
        let held = ctx.live_bytes() - before;
        assert!((i * 10_000..i * 11_000).contains(&held), "{held}");
    }
    // Names the context already has cost nothing more.
    let held = ctx.live_bytes();
    ctx.retain_var_names(ctx.nvars(), ctx.charge(50_000).unwrap())
        .unwrap();
    assert_eq!(ctx.live_bytes(), held);
}

/// The parser's work on a callback's text is admitted before it runs, also where a short
/// text repeats long terms.
#[test]
fn parsing_a_callbacks_text_is_admitted() {
    let store = store();
    let long = "n".repeat(2_000);
    let texts = [
        // each short name expands to a long IRI
        format!(
            "PREFIX l: <urn:{long}/> CONSTRUCT {{ {} }} WHERE {{}}",
            "l:a l:b l:c . ".repeat(100)
        ),
        // an object list repeats its long subject
        format!(
            "CONSTRUCT {{ <urn:{long}> <urn:p> {} }} WHERE {{}}",
            vec!["1"; 900].join(",")
        ),
        // each nested sub-select lists the variables again
        format!(
            "CONSTRUCT {{ ?resource <urn:p> ?{long} }} WHERE {{ {} ?resource <urn:p> ?{long} {} }}",
            "{ SELECT * {".repeat(40),
            "} }".repeat(40)
        ),
    ];
    for text in texts {
        let mut opts = options(move |_, _| Ok(text.clone()));
        for run in [eager, streamed] {
            opts.max_memory_bytes = None;
            run(&store, "DESCRIBE <urn:a>", &opts).unwrap();
        }
        opts.max_memory_bytes = Some(1 << 20);
        both_fail(&store, &opts, |e| matches!(e, Error::BudgetExceeded(_)));
    }
}

/// The parser copies the prefixes it is given, whether the text uses them or not, and
/// their bytes are admitted with the text's.
#[test]
fn the_prefixes_a_callbacks_text_is_parsed_with_are_admitted() {
    let store = store();
    let with = |prefixes: Vec<(String, String)>, limit: u64| {
        let answer = |_: &ScalarContext<'_>, _: &Term| -> Answer { Ok(COPY.into()) };
        let handler = CallbackHandler::new("test", prefixes, answer).unwrap();
        let mut opts = QueryOptions::default();
        opts.describe.mode = handler.mode();
        opts.describe_handler = Some(Arc::new(handler));
        opts.max_memory_bytes = Some(limit);
        opts
    };
    let iri = format!("urn:{}/", "n".repeat(4_000));
    let few_long = (0..1_000).map(|i| (format!("p{i}"), iri.clone()));
    // short ones, whose map takes most of the memory
    let many = (0..20_000).map(|i| (format!("p{i}"), "urn:x:".to_owned()));
    for given in [few_long.collect::<Vec<_>>(), many.collect()] {
        let limit = 3 << 20;
        for run in [eager, streamed] {
            run(&store, DESCRIBE, &with(Vec::new(), limit)).unwrap();
            run(&store, DESCRIBE, &with(given.clone(), 256 << 20)).unwrap();
        }
        both_fail(&store, &with(given, limit), |e| {
            matches!(e, Error::BudgetExceeded(_))
        });
    }
}

/// A limit ends the description at the same resource whatever the batches are, also when a
/// row binds several, for a callback and for the built-in modes.
#[test]
fn a_limit_keeps_the_same_resources_eagerly_and_streamed() {
    let store = store();
    let q = "DESCRIBE ?x ?y WHERE { VALUES (?x ?y) { (<urn:a> <urn:b>) (<urn:c> <urn:p>) } }";
    let mut opts = options(|_, _| Ok("CONSTRUCT { ?resource a <urn:Seen> } WHERE {}".into()));
    let mut asked = Vec::new();
    for limit in 1..=4 {
        opts.describe.max_triples = Some(limit);
        let got = eager(&store, q, &opts).unwrap();
        assert_eq!(got.len(), limit as usize);
        assert_eq!(streamed(&store, q, &opts).unwrap(), got, "{limit}");
        asked.push(got);
    }
    // the second resource is the other one of the first row
    assert!(asked[0].iter().all(|t| t.contains("urn:a")));
    assert!(asked[1].iter().any(|t| t.contains("urn:b")), "{asked:?}");
    for limit in 1..=3 {
        let mut opts = QueryOptions::default();
        opts.describe.max_triples = Some(limit);
        let got = eager(&store, q, &opts).unwrap();
        assert_eq!(streamed(&store, q, &opts).unwrap(), got, "{limit}");
    }
}

/// Parsing, keeping, replacing and freeing a deep query fit a thread whose stack holds
/// none of them, and so does refusing one.
#[test]
fn deep_callback_queries_fit_a_small_stack() {
    let nested = |open: &str, close: &str, levels: usize| {
        format!(
            "CONSTRUCT {{ ?resource <urn:p> ?o }} WHERE {{ {} ?resource <urn:p> ?o {} }}",
            open.repeat(levels),
            close.repeat(levels)
        )
    };
    let levels = 200;
    let deep = [
        (nested("{ SELECT * {", "} }", levels / 2), None),
        (
            nested("OPTIONAL { ?resource <urn:p> ?o . ", "}", levels),
            None,
        ),
        (
            nested("{", "} UNION { ?o <urn:p> ?resource }", levels),
            None,
        ),
        // valid SPARQL that no handler may use, and a syntax error at the bottom
        (
            nested("OPTIONAL { BIND(RAND() AS ?r) ", "}", levels),
            Some("deterministic CONSTRUCT"),
        ),
        (nested("{", "?o }", levels), Some("syntax error")),
    ];
    std::thread::Builder::new()
        .stack_size(512 << 10)
        .spawn(move || {
            let store = store();
            for (i, (text, refusal)) in deep.into_iter().enumerate() {
                let opts = options(move |_, _| Ok(text.clone()));
                for run in [eager, streamed] {
                    match (run(&store, DESCRIBE, &opts), refusal) {
                        (Ok(_), None) => {}
                        (Err(e), Some(want)) if e.to_string().contains(want) => {}
                        (got, _) => panic!("{i}: {got:?}"),
                    }
                }
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

//! Application DESCRIBE handlers: the callback boundary, the query's controls around it
//! and the memory its queries hold.

use super::*;
use crate::io::Source as LoadSource;
use crate::sparql::pool::QueryPool;
use crate::sparql::{CursorOptions, QueryExecution, QueryOptions, query, query_cursor};
use crate::store::{Store, StoreOptions};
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

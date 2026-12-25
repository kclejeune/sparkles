//! The text that a DESCRIBE callback returns is admitted before it is scanned and parsed.
//! The tests count what the calling thread allocates, so they see memory that a query took
//! before its budget refused it.

use super::caller_allocations::{Measurement, measure};
use oxrdf::Term;
use oxrdfio::RdfFormat;
use sparkles_core::Error;
use sparkles_core::io::Source;
use sparkles_core::sparql::describe::CallbackHandler;
use sparkles_core::sparql::extensions::{ScalarContext, ScalarError};
use sparkles_core::sparql::{QueryOptions, query};
use sparkles_core::store::{Store, StoreOptions};
use std::sync::Arc;

/// Describe a resource with `text`, which every caller here expects to be refused.
fn refusal(text: &str, budget: Option<u64>) -> (Error, Measurement) {
    let text = text.to_owned();
    let answer =
        move |_: &ScalarContext<'_>, _: &Term| -> Result<String, ScalarError> { Ok(text.clone()) };
    let handler = CallbackHandler::new("test", Vec::new(), answer).unwrap();
    let mut opts = QueryOptions {
        max_memory_bytes: budget,
        ..Default::default()
    };
    opts.describe.mode = handler.mode();
    opts.describe_handler = Some(Arc::new(handler));
    let store = Store::in_memory(StoreOptions::default());
    let data = Source::from_bytes(b"<urn:a> <urn:p> 1 .".to_vec(), RdfFormat::Turtle, None);
    store.load(&[data]).unwrap();
    let (result, measured) = measure(|| query(store.snapshot(), "DESCRIBE <urn:a>", &opts));
    let error = result.err().expect("the text is refused");
    (error, measured)
}

/// The parser copies a whole property path for each object of a list, so a short text can
/// take many times the memory of its own terms.
#[test]
fn a_path_repeated_for_each_object_is_admitted_before_it_is_parsed() {
    // A negated set is one path operator, however many IRIs it holds. Alternatives would be
    // plan levels for each object, and the limit on those would refuse the query first.
    let path = |n| {
        let steps: Vec<_> = (0..n).map(|i| format!("l:p{i}")).collect();
        format!("!({})", steps.join(" | "))
    };
    let objects = |n| {
        let objects: Vec<_> = (0..n).map(|i: usize| i.to_string()).collect();
        objects.join(", ")
    };
    let budget = 32 << 20;
    // the datatype or the language tag of a subject is not the predicate
    for subject in ["?resource", "\"x\"^^<urn:type>", "\"x\"@en"] {
        // RAND() makes the engine refuse the query once it is parsed, so that none runs.
        let text = format!(
            "PREFIX l: <urn:{}/> CONSTRUCT {{ ?resource l:p 1 }} \
             WHERE {{ {subject} {} {} . BIND(RAND() AS ?r) }}",
            "n".repeat(500),
            path(300),
            objects(300)
        );
        let (error, measured) = refusal(&text, None);
        assert!(
            error.to_string().contains("deterministic CONSTRUCT"),
            "{subject}: {error:?}"
        );
        assert!(measured.peak > budget, "{subject}: {} bytes", measured.peak);
        let (error, measured) = refusal(&text, Some(budget as u64));
        assert!(
            matches!(error, Error::BudgetExceeded(_)),
            "{subject}: {error:?}"
        );
        assert!(
            measured.peak < 4 << 20,
            "{subject}: {} bytes",
            measured.peak
        );
    }
}

/// A malformed text that nests deeper than the parser goes is refused with bounded scratch
/// memory.
#[test]
fn a_deep_malformed_text_is_scanned_in_bounded_memory() {
    let text = format!(
        "CONSTRUCT {{ ?resource <urn:p> 1 }} WHERE {{ SELECT * {}",
        "{".repeat(400_000)
    );
    let (error, measured) = refusal(&text, Some(1 << 20));
    assert!(error.to_string().contains("nested deeper"), "{error:?}");
    assert!(measured.peak < 2 << 20, "{} bytes", measured.peak);
    // the text and the scratch memory of the scan are charged
    let (error, measured) = refusal(&text, Some(256 << 10));
    assert!(matches!(error, Error::BudgetExceeded(_)), "{error:?}");
    assert!(measured.peak < 1 << 20, "{} bytes", measured.peak);
}

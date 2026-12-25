use super::*;
use oxrdf::Literal;
use sparkles::Dataset;
use sparkles::sparql::extensions::ExtensionRegistry;
use sparkles::sparql::{QueryOptions, query};
use std::collections::HashMap;
use std::sync::Mutex;

const SCALAR: &str = "urn:test:double";
const AGGREGATE: &str = "urn:test:total";

fn number(term: &Term) -> Option<i64> {
    match term {
        Term::Literal(l) => l.value().parse().ok(),
        _ => None,
    }
}

/// Doubles integers and records the rows of every crossing.
#[derive(Clone, Default)]
struct Double {
    crossings: Arc<Mutex<Vec<usize>>>,
    fail_at: Option<i64>,
    short: bool,
}

impl ForeignScalar for Double {
    fn call(
        &self,
        _: &ScalarContext<'_>,
        rows: &[Vec<Term>],
    ) -> Result<Vec<Option<Term>>, ScalarError> {
        self.crossings.lock().unwrap().push(rows.len());
        let mut out = Vec::new();
        for row in rows {
            let value = number(&row[0]);
            if value.is_some() && value == self.fail_at {
                return Err(CallbackFailure::new("java.lang.IllegalStateException").into());
            }
            out.push(value.map(|v| Literal::from(v * 2).into()));
        }
        if self.short {
            out.pop();
        }
        Ok(out)
    }
}

#[derive(Debug, PartialEq)]
enum Event {
    Rows(usize),
    Finish(Option<usize>),
    Discard,
}

/// Adds up the products of its arguments. The batch that crosses is the products.
#[derive(Clone, Default)]
struct Total {
    groups: Arc<Mutex<HashMap<u64, i64>>>,
    events: Arc<Mutex<Vec<Event>>>,
    refuse: bool,
    fail: bool,
    fail_discard: Option<ScalarError>,
}

impl ForeignAggregate for Total {
    type Batch = Vec<Option<i64>>;

    fn encode(&self, rows: &mut dyn ExactSizeIterator<Item = &[Term]>) -> (Self::Batch, u64) {
        let batch: Vec<_> = rows
            .map(|row| row.iter().map(number).product::<Option<i64>>())
            .collect();
        let bytes = batch.len() as u64 * 16;
        (batch, bytes)
    }

    fn accumulate(
        &self,
        _: &AggregateContext<'_>,
        group: u64,
        rows: Option<Self::Batch>,
        finish: bool,
    ) -> Result<Accumulated, ScalarError> {
        let len = rows.as_ref().map(Vec::len);
        self.events.lock().unwrap().push(if finish {
            Event::Finish(len)
        } else {
            Event::Rows(len.unwrap())
        });
        let mut groups = self.groups.lock().unwrap();
        let total = groups.entry(group).or_default();
        if self.fail {
            return Err(CallbackFailure::new("boom").into());
        }
        let sum: Option<i64> = rows.unwrap_or_default().into_iter().sum();
        let Some(sum) = sum.filter(|_| !self.refuse) else {
            groups.remove(&group);
            return Ok(Accumulated::Expression);
        };
        *total += sum;
        if !finish {
            return Ok(Accumulated::More);
        }
        let total = groups.remove(&group).unwrap();
        Ok(Accumulated::Value(Literal::from(total).into()))
    }

    fn discard(&self, group: u64) -> Result<(), ScalarError> {
        self.events.lock().unwrap().push(Event::Discard);
        self.groups.lock().unwrap().remove(&group);
        self.fail_discard.clone().map_or(Ok(()), Err)
    }
}

fn dataset(rows: usize) -> Dataset {
    let ds = Dataset::memory();
    let mut text = String::from("INSERT DATA {");
    for i in 0..rows {
        text.push_str(&format!("<urn:s{i:06}> <urn:g> {}; <urn:v> {i} . ", i % 2));
    }
    text.push('}');
    ds.update(&text).unwrap();
    ds
}

fn run(
    ds: &Dataset,
    text: &str,
    scalar_fn: Double,
    total: Total,
    arity: usize,
) -> sparkles::Result<Vec<Vec<Option<i64>>>> {
    let mut registry = ExtensionRegistry::builder();
    registry.register_scalar(scalar(SCALAR, 1..=1, Volatility::Immutable, scalar_fn)?)?;
    registry.register_aggregate(aggregate(AGGREGATE, arity, Volatility::Immutable, total)?)?;
    let options = QueryOptions {
        extensions: Some(registry.build()),
        ..Default::default()
    };
    Ok(query(ds.store().snapshot(), text, &options)?
        .rows()
        .unwrap()
        .iter()
        .map(|row| {
            row.values()
                .iter()
                .map(|v| v.as_ref().and_then(number))
                .collect()
        })
        .collect())
}

#[test]
fn a_scalar_crosses_once_per_batch_and_keeps_its_rows() {
    let ds = dataset(2500);
    let double = Double::default();
    let rows = run(
        &ds,
        "SELECT ?v ?d { ?s <urn:v> ?v BIND(<urn:test:double>(?v) AS ?d) }",
        double.clone(),
        Total::default(),
        1,
    )
    .unwrap();
    assert_eq!(rows.len(), 2500);
    assert!(rows.iter().all(|r| r[1] == r[0].map(|v| v * 2)));
    let crossings = double.crossings.lock().unwrap();
    assert_eq!(crossings.iter().sum::<usize>(), 2500);
    assert!(crossings.len() <= 4, "{crossings:?}");
}

#[test]
fn a_scalar_error_is_a_rows_and_a_failure_is_the_querys() {
    let ds = dataset(10);
    let text = "SELECT ?v ?d { ?s <urn:v> ?v BIND(<urn:test:double>(IF(?v = 3, 'x', ?v)) AS ?d) }";
    let rows = run(&ds, text, Double::default(), Total::default(), 1).unwrap();
    assert_eq!(rows.iter().filter(|r| r[1].is_none()).count(), 1);
    let failing = Double {
        fail_at: Some(7),
        ..Default::default()
    };
    let error = run(&ds, text, failing, Total::default(), 1).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("java.lang.IllegalStateException"),
        "{error}"
    );
    let short = Double {
        short: true,
        ..Default::default()
    };
    let error = run(&ds, text, short, Total::default(), 1).unwrap_err();
    assert!(error.to_string().contains("cardinality"), "{error}");
}

#[test]
fn a_group_of_one_batch_takes_one_crossing() {
    let ds = dataset(10);
    let total = Total::default();
    let rows = run(
        &ds,
        "SELECT ?g (AGG <urn:test:total>(?v) AS ?t) { ?s <urn:g> ?g; <urn:v> ?v } GROUP BY ?g ORDER BY ?g",
        Double::default(),
        total.clone(),
        1,
    )
    .unwrap();
    assert_eq!(rows, [[Some(0), Some(20)], [Some(1), Some(25)]]);
    assert_eq!(
        *total.events.lock().unwrap(),
        [Event::Finish(Some(5)), Event::Finish(Some(5))]
    );
    assert!(total.groups.lock().unwrap().is_empty());
}

#[test]
fn a_long_group_crosses_in_batches_and_an_empty_one_once() {
    let ds = dataset(2100);
    let total = Total::default();
    let rows = run(
        &ds,
        "SELECT (AGG <urn:test:total>(?v, 2) AS ?t) { ?s <urn:v> ?v }",
        Double::default(),
        total.clone(),
        2,
    )
    .unwrap();
    assert_eq!(rows, [[Some(2100 * 2099)]]);
    assert_eq!(
        *total.events.lock().unwrap(),
        [
            Event::Rows(1024),
            Event::Rows(1024),
            Event::Finish(Some(52))
        ]
    );
    let total = Total::default();
    let rows = run(
        &ds,
        "SELECT (AGG <urn:test:total>(?v, 2) AS ?t) { ?s <urn:absent> ?v }",
        Double::default(),
        total.clone(),
        2,
    )
    .unwrap();
    assert_eq!(rows, [[Some(0)]]);
    assert_eq!(*total.events.lock().unwrap(), [Event::Finish(None)]);
}

#[test]
fn an_error_releases_the_group() {
    let ds = dataset(2100);
    let text = "SELECT (AGG <urn:test:total>(?v) AS ?t) { ?s <urn:v> ?v }";
    // The other side releases a group that it refuses.
    let total = Total {
        refuse: true,
        ..Default::default()
    };
    assert_eq!(
        run(&ds, text, Double::default(), total.clone(), 1).unwrap(),
        [[None]]
    );
    assert_eq!(*total.events.lock().unwrap(), [Event::Rows(1024)]);
    let total = Total {
        fail: true,
        ..Default::default()
    };
    let error = run(&ds, text, Double::default(), total.clone(), 1).unwrap_err();
    assert!(error.to_string().contains("boom"), "{error}");
    assert_eq!(
        *total.events.lock().unwrap(),
        [Event::Rows(1024), Event::Discard]
    );
    assert!(total.groups.lock().unwrap().is_empty());
}

/// The batch it holds back had been added before the argument failed.
#[test]
fn a_failed_argument_delivers_the_rows_before_it() {
    let ds = dataset(0);
    let text = "SELECT (AGG <urn:test:total>(?v) AS ?t) { VALUES ?v { 1 2 UNDEF 3 } }";
    let total = Total::default();
    assert_eq!(
        run(&ds, text, Double::default(), total.clone(), 1).unwrap(),
        [[None]]
    );
    assert_eq!(
        *total.events.lock().unwrap(),
        [Event::Rows(2), Event::Discard]
    );
    assert!(total.groups.lock().unwrap().is_empty());
    let total = Total {
        fail: true,
        ..Default::default()
    };
    let error = run(&ds, text, Double::default(), total.clone(), 1).unwrap_err();
    assert!(error.to_string().contains("boom"), "{error}");
}

/// The query goes on after a failed argument, so only the release itself can report that
/// it failed.
#[test]
fn a_failed_release_after_a_failed_argument_ends_the_query() {
    let ds = dataset(0);
    let text = "SELECT (AGG <urn:test:total>(?v) AS ?t) { VALUES ?v { 1 UNDEF } }";
    let run_with = |error: ScalarError| {
        let total = Total {
            fail_discard: Some(error),
            ..Default::default()
        };
        let result = run(&ds, text, Double::default(), total.clone(), 1);
        assert_eq!(
            *total.events.lock().unwrap(),
            [Event::Rows(1), Event::Discard]
        );
        result
    };
    let error = run_with(CallbackFailure::new("close failed").into()).unwrap_err();
    assert!(error.to_string().contains("close failed"), "{error}");
    // The group's value is unbound already.
    assert_eq!(run_with(ScalarError::Expression).unwrap(), [[None]]);
    // The error that ends the query comes before that of its cleanup.
    let total = Total {
        fail: true,
        fail_discard: Some(CallbackFailure::new("close failed").into()),
        ..Default::default()
    };
    let error = run(&ds, text, Double::default(), total.clone(), 1).unwrap_err();
    assert!(error.to_string().contains("boom"), "{error}");
    assert_eq!(
        *total.events.lock().unwrap(),
        [Event::Rows(1), Event::Discard]
    );
}

#[test]
fn a_failure_is_bounded_and_printable() {
    let failure = CallbackFailure::new(&format!("a\nb{}", "x".repeat(1000)));
    assert_eq!(failure.0.chars().count(), MAX_DETAIL);
    assert!(failure.0.starts_with("a b"));
}

//! Registered calls that take batches of rows, and aggregates with other arities (P03).

use oxrdf::{Literal, NamedNode, Term};
use sparkles_core::Error;
use sparkles_core::sparql::extensions::{
    AggregateAccumulator, AggregateContext, AggregateDescriptor, ExtensionRegistry,
    ExtensionRegistryBuilder, MAX_BATCH_ROWS, ScalarContext, ScalarDescriptor, ScalarError,
    ScalarFunction, ScalarResult,
};
use sparkles_core::sparql::update::{update, update_in};
use sparkles_core::sparql::{QueryOptions, explain, query};
use sparkles_core::store::{Store, StoreOptions};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

const F: &str = "urn:test:f";
const G: &str = "urn:test:g";
const AGG: &str = "urn:test:agg";

type Rows = Vec<Vec<Term>>;
type Call = dyn Fn(&ScalarContext<'_>, &[Term]) -> ScalarResult + Send + Sync;

/// A function that takes batches and keeps the argument rows of each.
#[derive(Clone)]
struct Batches {
    seen: Arc<Mutex<Vec<Rows>>>,
    call: Arc<Call>,
    rows: usize,
}

impl Batches {
    fn new(
        call: impl Fn(&ScalarContext<'_>, &[Term]) -> ScalarResult + Send + Sync + 'static,
    ) -> Self {
        Self {
            seen: Default::default(),
            call: Arc::new(call),
            rows: MAX_BATCH_ROWS,
        }
    }

    fn sizes(&self) -> Vec<usize> {
        self.seen.lock().unwrap().iter().map(Vec::len).collect()
    }

    /// The first argument of every row, in call order.
    fn firsts(&self) -> Vec<i64> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .flatten()
            .map(|row| int(&row[0]).unwrap())
            .collect()
    }

    fn clear(&self) {
        self.seen.lock().unwrap().clear();
    }
}

impl ScalarFunction for Batches {
    fn call(&self, _: &ScalarContext<'_>, _: &[Term]) -> ScalarResult {
        panic!("the engine calls the batch method")
    }

    fn call_batch(&self, context: &ScalarContext<'_>, rows: &[Vec<Term>]) -> Vec<ScalarResult> {
        self.seen.lock().unwrap().push(rows.to_vec());
        rows.iter().map(|row| (self.call)(context, row)).collect()
    }

    fn batch_rows(&self) -> usize {
        self.rows
    }
}

fn int(term: &Term) -> Option<i64> {
    match term {
        Term::Literal(l) => l.value().parse().ok(),
        _ => None,
    }
}

fn double() -> Batches {
    Batches::new(|_, args| {
        int(&args[0])
            .map(|v| Literal::from(v * 2).into())
            .ok_or(ScalarError::Expression)
    })
}

fn registry(functions: &[(&str, &Batches)]) -> ExtensionRegistryBuilder {
    let mut registry = ExtensionRegistry::builder();
    for (iri, f) in functions {
        registry
            .register_scalar(ScalarDescriptor::new(*iri, 0..=4, (*f).clone()).unwrap())
            .unwrap();
    }
    registry
}

fn options(functions: &[(&str, &Batches)]) -> QueryOptions {
    QueryOptions {
        extensions: Some(registry(functions).build()),
        ..Default::default()
    }
}

/// `n` subjects with `<urn:v>` 0..n, in subject order.
fn store(n: usize) -> Store {
    let store = Store::in_memory(StoreOptions::default());
    if n > 0 {
        let triples: String = (0..n)
            .map(|i| format!("<urn:s{i:06}> <urn:v> {i} . "))
            .collect();
        update(
            &store,
            &format!("INSERT DATA {{{triples}}}"),
            &Default::default(),
        )
        .unwrap();
    }
    store
}

fn run(store: &Store, text: &str, opts: &QueryOptions) -> Vec<Vec<Option<Term>>> {
    query(store.snapshot(), text, opts)
        .unwrap()
        .rows()
        .unwrap()
        .iter()
        .map(|row| row.values().to_vec())
        .collect()
}

fn ints(store: &Store, text: &str, opts: &QueryOptions) -> Vec<Vec<Option<i64>>> {
    run(store, text, opts)
        .iter()
        .map(|row| {
            row.iter()
                .map(|v| v.as_ref().and_then(int))
                .collect::<Vec<_>>()
        })
        .collect()
}

#[test]
fn a_bind_is_answered_in_batches_in_row_order() {
    let store = store(100_000);
    let f = double();
    let rows = ints(
        &store,
        &format!("SELECT ?x ?y {{ ?s <urn:v> ?x BIND(<{F}>(?x) AS ?y) }}"),
        &options(&[(F, &f)]),
    );
    assert_eq!(rows.len(), 100_000);
    assert!(rows.iter().all(|r| r[1] == r[0].map(|x| x * 2)));
    let sizes = f.sizes();
    assert!(sizes.len() <= 100, "{} calls", sizes.len());
    assert!(sizes.iter().all(|n| (1..=MAX_BATCH_ROWS).contains(n)));
    // Every row is called once, in the order of the input.
    let called = f.firsts();
    assert_eq!(
        called,
        rows.iter().map(|r| r[0].unwrap()).collect::<Vec<_>>()
    );
}

#[test]
fn projections_groups_filters_and_builtin_aggregates_take_batches() {
    let store = store(3000);
    let f = double();
    let opts = options(&[(F, &f)]);
    for (text, answer) in [
        (
            format!("SELECT (<{F}>(?x) AS ?y) {{ ?s <urn:v> ?x }}"),
            None,
        ),
        (
            format!("SELECT (COUNT(*) AS ?n) {{ ?s <urn:v> ?x FILTER(<{F}>(?x) < 100) }}"),
            Some(50),
        ),
        (
            format!("SELECT (SUM(<{F}>(?x)) AS ?n) {{ ?s <urn:v> ?x }}"),
            Some(3000 * 2999),
        ),
        (
            format!("SELECT (COUNT(*) AS ?n) {{ ?s <urn:v> ?x }} GROUP BY (<{F}>(?x) AS ?k)"),
            None,
        ),
    ] {
        f.clear();
        let rows = ints(&store, &text, &opts);
        if let Some(answer) = answer {
            assert_eq!(rows, [[Some(answer)]], "{text}");
        } else {
            assert_eq!(rows.len(), 3000, "{text}");
        }
        let sizes = f.sizes();
        assert_eq!(sizes.iter().sum::<usize>(), 3000, "{text}");
        assert!(sizes.len() <= 6, "{text}: {sizes:?}");
    }
}

#[test]
fn repeated_arguments_are_not_deduplicated() {
    let f = double();
    let rows = ints(
        &store(0),
        &format!("SELECT ?y {{ VALUES ?x {{ 1 1 2 1 }} BIND(<{F}>(?x) AS ?y) }}"),
        &options(&[(F, &f)]),
    );
    assert_eq!(rows, [[Some(2)], [Some(2)], [Some(4)], [Some(2)]]);
    assert_eq!(f.firsts(), [1, 1, 2, 1]);
}

#[test]
fn a_function_chooses_its_batch_size() {
    let mut f = double();
    f.rows = 3;
    let text = format!("SELECT ?y {{ VALUES ?x {{ 1 2 3 4 5 6 7 }} BIND(<{F}>(?x) AS ?y) }}");
    ints(&store(0), &text, &options(&[(F, &f)]));
    assert_eq!(f.sizes(), [3, 3, 1]);
    let plan = |f: &Batches| {
        let info = explain(store(0).snapshot(), &text, &options(&[(F, f)]))
            .unwrap()
            .1;
        serde_json::to_string(&info).unwrap()
    };
    assert!(plan(&f).contains("batches of up to 3 rows"));
    // Out of bounds sizes are brought into them.
    f.rows = 0;
    assert!(plan(&f).contains("singleton batch"));
    f.rows = usize::MAX;
    assert!(plan(&f).contains("batches of up to 1024 rows"));
}

#[test]
fn short_circuits_and_argument_errors_keep_their_calls() {
    let store = store(0);
    let f = double();
    let g = double();
    let opts = options(&[(F, &f), (G, &g)]);
    let values = "VALUES (?x ?z) { (1 1) (2 UNDEF) (3 3) (4 UNDEF) }";
    let check = |expr: &str, answer: [Option<i64>; 4], fs: &[i64], gs: &[i64]| {
        f.clear();
        g.clear();
        let rows = ints(
            &store,
            &format!("SELECT ?y {{ {values} BIND({expr} AS ?y) }}"),
            &opts,
        );
        let got: Vec<_> = rows.iter().map(|r| r[0]).collect();
        assert_eq!(got, answer, "{expr}");
        assert_eq!(f.firsts(), fs, "{expr}");
        assert_eq!(g.firsts(), gs, "{expr}");
    };
    // An unbound argument is an error before the call.
    check(
        &format!("<{F}>(?z)"),
        [Some(2), None, Some(6), None],
        &[1, 3],
        &[],
    );
    // The second operand is not reached where the first has no value.
    check(
        &format!("<{F}>(?z) + <{G}>(?x)"),
        [Some(4), None, Some(12), None],
        &[1, 3],
        &[1, 3],
    );
    // A call in an argument is answered first.
    check(
        &format!("<{F}>(<{G}>(?z))"),
        [Some(4), None, Some(12), None],
        &[2, 6],
        &[1, 3],
    );
    // Only the rows that choose an arm call its function.
    check(
        &format!("IF(<{F}>(?x) > 4, <{G}>(?x), 0)"),
        [Some(0), Some(0), Some(6), Some(8)],
        &[1, 2, 3, 4],
        &[3, 4],
    );
    check(
        &format!("COALESCE(<{F}>(?z), <{G}>(?x))"),
        [Some(2), Some(4), Some(6), Some(8)],
        &[1, 3],
        &[2, 4],
    );
    check(&format!("IF(?x > 4, <{F}>(?x), 7)"), [Some(7); 4], &[], &[]);
    // A built-in function that refuses an earlier argument does not reach the call.
    check(&format!("SUBSTR(1, <{F}>(?x))"), [None; 4], &[], &[]);
    check(&format!("CONCAT(1, STR(<{F}>(?x)))"), [None; 4], &[], &[]);
    check(
        &format!("STRLEN(SUBSTR('abcdefghij', <{F}>(?x)))"),
        [Some(9), Some(7), Some(5), Some(3)],
        &[1, 2, 3, 4],
        &[],
    );
    assert_eq!(f.sizes(), [1; 4]);
    // The first argument is always reached, so a call there takes batches.
    check(
        &format!("STRLEN(CONCAT(STR(<{F}>(?x)), STR(?z)))"),
        [Some(2), None, Some(2), None],
        &[1, 2, 3, 4],
        &[],
    );
    assert_eq!(f.sizes(), [4]);
    check(
        &format!("ABS(-<{F}>(?x))"),
        [Some(2), Some(4), Some(6), Some(8)],
        &[1, 2, 3, 4],
        &[],
    );
    assert_eq!(f.sizes(), [4]);
    assert_eq!(
        ints(
            &store,
            &format!("SELECT ?x {{ {values} FILTER(<{F}>(?x) > 2 && <{G}>(?x) < 8) }}"),
            &opts
        )
        .len(),
        2
    );
}

#[test]
fn filter_conjuncts_call_only_for_the_rows_that_are_left() {
    let store = store(2000);
    let f = double();
    let g = double();
    let rows = ints(
        &store,
        &format!("SELECT ?x {{ ?s <urn:v> ?x FILTER(<{F}>(?x) < 20) FILTER(<{G}>(?x) >= 10) }}"),
        &options(&[(F, &f), (G, &g)]),
    );
    assert_eq!(rows.len(), 5);
    let (all, left) = if f.firsts().len() == 2000 {
        (&f, &g)
    } else {
        (&g, &f)
    };
    assert_eq!(all.firsts().len(), 2000);
    assert!(left.firsts().len() < 2000);
}

#[test]
fn a_batch_ends_at_its_byte_ceiling() {
    let f = Batches::new(|_, args| match &args[0] {
        Term::Literal(l) => Ok(Literal::from(l.value().len() as i64).into()),
        _ => Err(ScalarError::Expression),
    });
    let half = "x".repeat(400_000);
    let text = format!(
        "SELECT ?y {{ VALUES ?n {{ 1 2 3 4 5 }} BIND(<{F}>(CONCAT(STR(?n), '{half}')) AS ?y) }}"
    );
    let rows = ints(&store(0), &text, &options(&[(F, &f)]));
    assert_eq!(rows, vec![[Some(400_001)]; 5]);
    assert_eq!(f.sizes(), [2, 2, 1]);
}

#[test]
fn a_batch_whose_results_exceed_the_byte_ceiling_ends_the_query() {
    let f = Batches::new(|_, _| Ok(Literal::from("x".repeat(400_000)).into()));
    let opts = options(&[(F, &f)]);
    let text =
        |values: &str| format!("SELECT ?y {{ VALUES ?x {{ {values} }} BIND(<{F}>(?x) AS ?y) }}");
    let store = store(0);
    assert_eq!(run(&store, &text("1 2"), &opts).len(), 2);
    // Each result is below the ceiling, and the three of one batch are not.
    let error = query(store.snapshot(), &text("1 2 3"), &opts)
        .err()
        .unwrap()
        .to_string();
    assert!(error.contains("output exceeds batch byte"), "{error}");
    let mut pairs = f.clone();
    pairs.rows = 2;
    let opts = options(&[(F, &pairs)]);
    assert_eq!(run(&store, &text("1 2 3"), &opts).len(), 3);
}

/// The arguments are plain variables, whose terms are charged directly. A refusal of that
/// charge while an earlier row is waiting must run the earlier row and try again. Decoding
/// the long literal takes eight times its length, which sets the least budget that one row
/// at a time needs. A waiting row then needs its own text on top.
#[test]
fn a_waiting_row_does_not_cost_the_next_one_its_memory() {
    let length = || {
        Batches::new(|_, args| match &args[0] {
            Term::Literal(l) => Ok(Literal::from(l.value().len() as i64).into()),
            _ => Err(ScalarError::Expression),
        })
    };
    let (short, long) = (100_000, 500_000);
    let text = format!(
        "SELECT ?y {{ VALUES ?x {{ '{}' '{}' }} BIND(<{F}>(?x) AS ?y) }}",
        "a".repeat(short),
        "b".repeat(long)
    );
    let store = store(0);
    let answer = |f: &Batches, budget: u64| {
        let mut opts = options(&[(F, f)]);
        opts.max_memory_bytes = Some(budget);
        query(store.snapshot(), &text, &opts)
            .ok()
            .and_then(|result| result.rows().ok().map(|rows| rows.iter().count()))
    };
    let single = |budget: u64| {
        let mut f = length();
        f.rows = 1;
        answer(&f, budget)
    };
    let least = (4_000_000..16_000_000)
        .step_by(20_000)
        .find(|&budget| single(budget).is_some())
        .expect("a budget that fits one row at a time");
    let mut sizes = Vec::new();
    for budget in (least..least + 200_000).step_by(20_000) {
        assert_eq!(single(budget), Some(2), "{budget}");
        let f = length();
        // The batch's own columns take a little more.
        assert_eq!(answer(&f, budget + 16_384), Some(2), "{budget}");
        sizes.push(f.sizes());
    }
    // The budgets reach from a refusal of the second row to room for both.
    assert_eq!(sizes.first().unwrap(), &[1, 1]);
    assert_eq!(sizes.last().unwrap(), &[2]);
}

#[test]
fn a_batch_shrinks_to_the_memory_that_is_left() {
    let f = Batches::new(|_, args| match &args[0] {
        Term::Literal(l) => Ok(Literal::from(l.value().len() as i64).into()),
        _ => Err(ScalarError::Expression),
    });
    let text = format!(
        "SELECT ?y {{ ?s <urn:v> ?n BIND(<{F}>(CONCAT(STR(?n), '{}')) AS ?y) }}",
        "x".repeat(2000)
    );
    let store = store(400);
    let mut opts = options(&[(F, &f)]);
    let rows = ints(&store, &text, &opts);
    assert_eq!((rows.len(), f.sizes()), (400, vec![400]));
    f.clear();
    opts.max_memory_bytes = Some(700_000);
    assert_eq!(ints(&store, &text, &opts), rows);
    assert_eq!(f.sizes().iter().sum::<usize>(), 400);
    assert!(f.sizes().len() > 1, "{:?}", f.sizes());
}

#[test]
fn the_first_fatal_row_ends_the_query_and_its_transaction() {
    let store = store(3000);
    let f = Batches::new(|_, args| match int(&args[0]).unwrap() {
        n @ (1500 | 1600) => Err(ScalarError::Execution(format!("row {n}"))),
        n if n % 2 == 0 => Err(ScalarError::Expression),
        n => Ok(Literal::from(n).into()),
    });
    let opts = options(&[(F, &f)]);
    let text = format!("SELECT ?y {{ ?s <urn:v> ?x BIND(COALESCE(<{F}>(?x), 1) AS ?y) }}");
    let error = query(store.snapshot(), &text, &opts)
        .err()
        .unwrap()
        .to_string();
    assert!(error.contains("row 1500"), "{error}");
    let mut transaction = store.write();
    let change = format!(
        "INSERT DATA {{ <urn:a> <urn:b> 1 }}; INSERT {{ ?s <urn:c> ?y }} WHERE {{ ?s <urn:v> ?x BIND(<{F}>(?x) AS ?y) }}"
    );
    assert!(update_in(&mut transaction, &change, &opts).is_err());
    assert!(transaction.commit().is_err());
    assert!(run(&store, "SELECT * { <urn:a> ?p ?o }", &Default::default()).is_empty());
}

#[test]
fn a_panic_a_short_answer_and_a_bad_term_end_the_query() {
    struct Short;
    impl ScalarFunction for Short {
        fn call(&self, _: &ScalarContext<'_>, _: &[Term]) -> ScalarResult {
            unreachable!()
        }
        fn call_batch(&self, _: &ScalarContext<'_>, rows: &[Vec<Term>]) -> Vec<ScalarResult> {
            rows[1..].iter().map(|r| Ok(r[0].clone())).collect()
        }
    }
    let store = store(10);
    let text = format!("SELECT ?y {{ ?s <urn:v> ?x BIND(COALESCE(<{F}>(?x), 1) AS ?y) }}");
    let mut short = ExtensionRegistry::builder();
    short
        .register_scalar(ScalarDescriptor::new(F, 1..=1, Short).unwrap())
        .unwrap();
    let short = QueryOptions {
        extensions: Some(short.build()),
        ..Default::default()
    };
    let panics = Batches::new(|_, _| panic!("application panic"));
    let relative = Batches::new(|_, _| Ok(NamedNode::new_unchecked("relative").into()));
    for (opts, message) in [
        (short, "cardinality"),
        (options(&[(F, &panics)]), "panicked"),
        (options(&[(F, &relative)]), "invalid IRI"),
    ] {
        let error = query(store.snapshot(), &text, &opts)
            .err()
            .unwrap()
            .to_string();
        assert!(error.contains(message), "{error}");
    }
}

#[test]
fn cancellation_stops_before_the_next_batch() {
    let cancelled = Arc::new(AtomicBool::new(false));
    let cancel = cancelled.clone();
    let f = Batches::new(move |_, args| {
        cancel.store(true, Ordering::SeqCst);
        Ok(args[0].clone())
    });
    let mut opts = options(&[(F, &f)]);
    opts.cancel = Some(cancelled);
    let text = format!("SELECT ?y {{ ?s <urn:v> ?x BIND(<{F}>(?x) AS ?y) }}");
    assert!(matches!(
        query(store(5000).snapshot(), &text, &opts),
        Err(Error::Cancelled)
    ));
    assert_eq!(f.sizes().len(), 1);
}

#[test]
fn a_deadline_and_a_suppressed_budget_refusal_end_the_query() {
    let slow = Batches::new(|_, args| {
        std::thread::sleep(std::time::Duration::from_millis(2));
        Ok(args[0].clone())
    });
    let mut opts = options(&[(F, &slow)]);
    opts.timeout = Some(std::time::Duration::from_millis(100));
    let text = format!("SELECT ?y {{ ?s <urn:v> ?x BIND(<{F}>(?x) AS ?y) }}");
    assert!(matches!(
        query(store(3000).snapshot(), &text, &opts),
        Err(Error::Timeout)
    ));
    let greedy = Batches::new(|context, args| {
        let _ = context.charge(1 << 40);
        Ok(args[0].clone())
    });
    let mut opts = options(&[(F, &greedy)]);
    opts.max_memory_bytes = Some(1 << 24);
    assert!(matches!(
        query(store(10).snapshot(), &text, &opts),
        Err(Error::BudgetExceeded(_))
    ));
}

#[test]
fn a_row_returns_only_its_own_stored_blank_nodes() {
    let store = Store::in_memory(StoreOptions::default());
    update(
        &store,
        "INSERT DATA { _:a <urn:v> 1 . _:b <urn:v> 2 }",
        &Default::default(),
    )
    .unwrap();
    let text = format!("SELECT ?s ?y {{ ?s <urn:v> ?x BIND(<{F}>(?s) AS ?y) }} ORDER BY ?x");
    let same = Batches::new(|_, args| Ok(args[0].clone()));
    for row in run(&store, &text, &options(&[(F, &same)])) {
        assert_eq!(row[0], row[1]);
    }
    assert_eq!(same.sizes(), [2]);
    // The node of another row of the batch is not this row's to name.
    let first = Arc::new(Mutex::new(None));
    let swap = Batches::new(move |_, args| {
        Ok(first
            .lock()
            .unwrap()
            .get_or_insert_with(|| args[0].clone())
            .clone())
    });
    let rows = run(&store, &text, &options(&[(F, &swap)]));
    assert_eq!(rows.iter().filter(|r| r[0] == r[1]).count(), 1);
}

#[test]
fn an_expression_that_reads_the_solution_keeps_single_calls() {
    let store = store(3);
    let f = double();
    let rows = run(
        &store,
        &format!(
            "SELECT ?x (<{F}>(?x) AS ?y) {{ ?s <urn:v> ?x FILTER(EXISTS {{ ?s <urn:v> ?x }} && <{F}>(?x) > 0) }}"
        ),
        &options(&[(F, &f)]),
    );
    assert_eq!(rows.len(), 2);
}

/// Collects its argument rows and answers with a text of them.
struct Collect {
    rows: Vec<String>,
    batches: Arc<Mutex<Vec<usize>>>,
}

impl AggregateAccumulator for Collect {
    fn add_row(&mut self, _: &AggregateContext<'_>, arguments: &[Term]) -> Result<(), ScalarError> {
        if arguments.iter().any(|a| int(a) == Some(13)) {
            return Err(ScalarError::Expression);
        }
        if arguments.iter().any(|a| int(a) == Some(-1)) {
            return Err(ScalarError::Execution("a fatal row".into()));
        }
        self.rows.push(
            arguments
                .iter()
                .map(|a| int(a).unwrap().to_string())
                .collect::<Vec<_>>()
                .join("-"),
        );
        Ok(())
    }

    fn add_rows(
        &mut self,
        context: &AggregateContext<'_>,
        rows: &[Vec<Term>],
    ) -> Result<(), ScalarError> {
        self.batches.lock().unwrap().push(rows.len());
        rows.iter().try_for_each(|row| self.add_row(context, row))
    }

    fn finish(&mut self, _: &AggregateContext<'_>) -> ScalarResult {
        self.rows.sort();
        Ok(Literal::from(format!("[{}]", self.rows.join(" "))).into())
    }
}

fn collect(arity: usize) -> (QueryOptions, Arc<Mutex<Vec<usize>>>) {
    let batches = Arc::new(Mutex::new(Vec::new()));
    let seen = batches.clone();
    let mut registry = ExtensionRegistry::builder();
    registry
        .register_aggregate(
            AggregateDescriptor::new(AGG, arity, move |_: &AggregateContext<'_>| {
                Ok(Box::new(Collect {
                    rows: Vec::new(),
                    batches: seen.clone(),
                }) as Box<dyn AggregateAccumulator>)
            })
            .unwrap(),
        )
        .unwrap();
    let opts = QueryOptions {
        extensions: Some(registry.build()),
        ..Default::default()
    };
    (opts, batches)
}

fn texts(rows: Vec<Vec<Option<Term>>>) -> Vec<Option<String>> {
    rows.into_iter()
        .map(|mut row| match row.pop().unwrap() {
            Some(Term::Literal(l)) => Some(l.value().to_owned()),
            None => None,
            other => panic!("{other:?}"),
        })
        .collect()
}

#[test]
fn aggregates_take_two_three_and_no_arguments() {
    let store = store(0);
    let values = "VALUES (?g ?a ?b) { (1 1 2) (1 1 2) (1 3 4) (2 5 6) }";
    let (opts, _) = collect(2);
    let run = |text: &str, opts: &QueryOptions| texts(run(&store, text, opts));
    assert_eq!(
        run(
            &format!(
                "SELECT ?g (AGG <{AGG}>(?a, ?b) AS ?r) {{ {values} }} GROUP BY ?g ORDER BY ?g"
            ),
            &opts
        ),
        [Some("[1-2 1-2 3-4]".into()), Some("[5-6]".into())]
    );
    // DISTINCT compares whole argument rows.
    assert_eq!(
        run(
            &format!("SELECT (AGG <{AGG}>(DISTINCT ?g, ?a) AS ?r) {{ {values} }}"),
            &opts
        ),
        [Some("[1-1 1-3 2-5]".into())]
    );
    assert_eq!(
        run(
            &format!(
                "SELECT ?g {{ {values} }} GROUP BY ?g HAVING(AGG <{AGG}>(?a, ?b + 1) = '[5-7]')"
            ),
            &opts
        )
        .len(),
        1
    );
    let (opts, _) = collect(3);
    assert_eq!(
        run(
            &format!("SELECT (AGG <{AGG}>(?a, 7, ?b) AS ?r) {{ VALUES (?a ?b) {{ (1 2) }} }}"),
            &opts
        ),
        [Some("[1-7-2]".into())]
    );
    let (opts, batches) = collect(0);
    assert_eq!(
        run(
            &format!("SELECT (AGG <{AGG}>() AS ?r) {{ {values} }}"),
            &opts
        ),
        [Some("[   ]".into())]
    );
    assert_eq!(*batches.lock().unwrap(), [4]);
}

#[test]
fn aggregates_with_several_arguments_keep_the_error_and_empty_group_rules() {
    let store = store(0);
    let (opts, batches) = collect(2);
    let text = |values: &str| {
        format!("SELECT (AGG <{AGG}>(?a, ?b) AS ?r) {{ VALUES (?a ?b) {{ {values} }} }}")
    };
    // An argument without a value, or an error of the accumulator, leaves the group unbound.
    assert_eq!(texts(run(&store, &text("(1 2) (3 UNDEF)"), &opts)), [None]);
    // The solutions before the failed one had reached the accumulator, and those after it
    // do not.
    assert_eq!(*batches.lock().unwrap(), [1]);
    assert_eq!(
        texts(run(&store, &text("(3 UNDEF) (-1 2) (4 UNDEF)"), &opts)),
        [None]
    );
    assert_eq!(*batches.lock().unwrap(), [1]);
    let error = query(store.snapshot(), &text("(-1 2) (3 UNDEF)"), &opts)
        .err()
        .unwrap()
        .to_string();
    assert!(error.contains("a fatal row"), "{error}");
    assert_eq!(texts(run(&store, &text("(1 2) (13 1)"), &opts)), [None]);
    assert_eq!(texts(run(&store, &text(""), &opts)), [Some("[]".into())]);
}

#[test]
fn a_large_group_arrives_in_batches() {
    let store = store(2500);
    let (opts, batches) = collect(2);
    let rows = run(
        &store,
        &format!("SELECT (AGG <{AGG}>(?x, ?x) AS ?r) {{ ?s <urn:v> ?x FILTER(?x != 13) }}"),
        &opts,
    );
    assert_eq!(texts(rows)[0].as_ref().unwrap().split(' ').count(), 2499);
    assert_eq!(*batches.lock().unwrap(), [1024, 1024, 451]);
}

#[test]
fn a_group_batch_shrinks_to_the_memory_that_is_left() {
    struct Count(i64, Arc<Mutex<Vec<usize>>>);
    impl AggregateAccumulator for Count {
        fn add_batch(
            &mut self,
            _: &AggregateContext<'_>,
            terms: &[Term],
        ) -> Result<(), ScalarError> {
            self.0 += terms.len() as i64;
            self.1.lock().unwrap().push(terms.len());
            Ok(())
        }
        fn finish(&mut self, _: &AggregateContext<'_>) -> ScalarResult {
            Ok(Literal::from(self.0).into())
        }
    }
    let batches = Arc::new(Mutex::new(Vec::new()));
    let seen = batches.clone();
    let mut registry = ExtensionRegistry::builder();
    registry
        .register_aggregate(
            AggregateDescriptor::new(AGG, 1, move |_: &AggregateContext<'_>| {
                Ok(Box::new(Count(0, seen.clone())) as Box<dyn AggregateAccumulator>)
            })
            .unwrap(),
        )
        .unwrap();
    let mut opts = QueryOptions {
        extensions: Some(registry.build()),
        ..Default::default()
    };
    let store = store(400);
    let text = format!(
        "SELECT (AGG <{AGG}>(CONCAT(STR(?n), '{}')) AS ?r) {{ ?s <urn:v> ?n }}",
        "x".repeat(2000)
    );
    assert_eq!(ints(&store, &text, &opts), [[Some(400)]]);
    assert_eq!(*batches.lock().unwrap(), [400]);
    batches.lock().unwrap().clear();
    // The computed arguments are kept for the query, and a full batch copies them all.
    opts.max_memory_bytes = Some(1_300_000);
    assert_eq!(ints(&store, &text, &opts), [[Some(400)]]);
    assert!(batches.lock().unwrap().len() > 1);
}

#[test]
fn an_arity_mismatch_fails_at_planning_and_an_unknown_aggregate_is_unbound() {
    let store = store(0);
    let (opts, _) = collect(2);
    for arguments in ["", "?a", "?a, ?a, ?a"] {
        let text = format!("SELECT (AGG <{AGG}>({arguments}) AS ?r) {{ VALUES ?a {{ 1 }} }}");
        assert!(query(store.snapshot(), &text, &opts).is_err(), "{text}");
        assert!(explain(store.snapshot(), &text, &opts).is_err(), "{text}");
    }
    for arguments in ["", "?a", "?a, ?a"] {
        let text = format!("SELECT (AGG <urn:unknown>({arguments}) AS ?r) {{ VALUES ?a {{ 1 }} }}");
        assert_eq!(run(&store, &text, &opts), [[None]], "{text}");
    }
    assert!(
        AggregateDescriptor::new(AGG, 129, |_: &AggregateContext<'_>| {
            Err::<Box<dyn AggregateAccumulator>, _>(ScalarError::Expression)
        })
        .is_err()
    );
}

#[test]
fn an_accumulator_without_row_support_fails_the_query() {
    struct Unary;
    impl AggregateAccumulator for Unary {
        fn add(&mut self, _: &AggregateContext<'_>, _: &Term) -> Result<(), ScalarError> {
            Ok(())
        }
        fn finish(&mut self, _: &AggregateContext<'_>) -> ScalarResult {
            Ok(Literal::from(1).into())
        }
    }
    let mut registry = ExtensionRegistry::builder();
    registry
        .register_aggregate(
            AggregateDescriptor::new(AGG, 2, |_: &AggregateContext<'_>| {
                Ok(Box::new(Unary) as Box<dyn AggregateAccumulator>)
            })
            .unwrap(),
        )
        .unwrap();
    let opts = QueryOptions {
        extensions: Some(registry.build()),
        ..Default::default()
    };
    let text = format!("SELECT (AGG <{AGG}>(?a, ?a) AS ?r) {{ VALUES ?a {{ 1 }} }}");
    let error = query(store(0).snapshot(), &text, &opts)
        .err()
        .unwrap()
        .to_string();
    assert!(error.contains("does not take 2 arguments"), "{error}");
}

#[test]
fn a_call_with_other_arities_survives_formatting() {
    for text in [
        format!("SELECT (AGG <{AGG}>(?a, ?b) AS ?r) WHERE {{ ?a ?p ?b }}"),
        format!("SELECT (AGG <{AGG}>(DISTINCT ?a, ?b + 1) AS ?r) WHERE {{ ?a ?p ?b }}"),
        format!("SELECT (AGG <{AGG}>() AS ?r) WHERE {{ ?a ?p ?b }}"),
    ] {
        let parse = |text: &str| spargebra::SparqlParser::new().parse_query(text).unwrap();
        let parsed = parse(&text);
        let printed = parsed.to_string();
        assert!(printed.contains(&format!("AGG <{AGG}>(")), "{printed}");
        // Printing adds a subquery at every round, as for any aggregate, so only the
        // calls are compared.
        let call = |text: &str| {
            let from = text.find("AGG <").unwrap();
            text[from..from + text[from..].find(" AS ").unwrap()].to_string()
        };
        assert_eq!(call(&parse(&printed).to_string()), call(&printed));
        assert!(parsed.to_sse().contains(&format!("(agg <{AGG}>")));
    }
    let nested = format!("SELECT (AGG <{AGG}>(?a, SUM(?b)) AS ?r) WHERE {{ ?a ?p ?b }}");
    assert!(spargebra::SparqlParser::new().parse_query(&nested).is_err());
    let empty = format!("SELECT (AGG <{AGG}>(DISTINCT) AS ?r) WHERE {{ ?a ?p ?b }}");
    assert!(spargebra::SparqlParser::new().parse_query(&empty).is_err());
}

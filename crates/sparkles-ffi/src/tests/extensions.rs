//! Java functions, played by Rust implementations of the callback interfaces.

use super::*;
use crate::{
    FfiAggregateFunction, FfiCallbackError, FfiExtensions, FfiScalarFunction, FfiVolatility,
};
use std::collections::HashMap;

const DOUBLE: &str = "urn:test:double";
const LAST: &str = "urn:test:last";

type Rows = Vec<Vec<Term>>;

/// Decode a batch of argument rows as Java does.
fn arguments(batch: &[u8]) -> Rows {
    if batch.is_empty() {
        return Vec::new();
    }
    assert_eq!(batch[0], encode::ENCODING_VERSION as u8);
    let rows = u32::from_le_bytes(batch[1..5].try_into().unwrap());
    let columns = u16::from_le_bytes(batch[5..7].try_into().unwrap());
    let none = |_: &str| None;
    let mut reader = Reader::new(&batch[7..], &none);
    let out = (0..rows)
        .map(|_| {
            (0..columns)
                .map(|_| match reader.item().unwrap() {
                    Item::Term(t) => t,
                    other => panic!("{other:?}"),
                })
                .collect()
        })
        .collect();
    assert!(reader.at_end());
    out
}

fn answer(values: &[Option<Term>]) -> Vec<u8> {
    let mut buf = Vec::new();
    for value in values {
        match value {
            Some(term) => write_term(&mut buf, term, &|_| None),
            None => buf.push(NONE),
        }
    }
    buf
}

type Call = dyn Fn(Rows) -> Result<Vec<u8>, FfiCallbackError> + Send + Sync;

#[derive(Clone)]
struct Scalar {
    crossings: Arc<Mutex<Vec<usize>>>,
    call: Arc<Call>,
}

impl Scalar {
    fn new(
        call: impl Fn(Rows) -> Result<Vec<u8>, FfiCallbackError> + Send + Sync + 'static,
    ) -> Self {
        Self {
            crossings: Default::default(),
            call: Arc::new(call),
        }
    }
}

impl FfiScalarFunction for Scalar {
    fn call_batch(&self, rows: Vec<u8>) -> Result<Vec<u8>, FfiCallbackError> {
        let rows = arguments(&rows);
        self.crossings.lock().push(rows.len());
        (self.call)(rows)
    }
}

fn double() -> Scalar {
    Scalar::new(|rows| {
        let values: Vec<_> = rows
            .iter()
            .map(|row| match &row[0] {
                Term::Literal(l) => l
                    .value()
                    .parse::<i64>()
                    .ok()
                    .map(|v| Literal::from(v * 2).into()),
                _ => None,
            })
            .collect();
        Ok(answer(&values))
    })
}

/// The arguments of a group's last row, as a nested use of the group state.
#[derive(Clone, Default)]
struct Last {
    groups: Arc<Mutex<HashMap<u64, Vec<Term>>>>,
    calls: Arc<Mutex<Vec<(usize, bool)>>>,
    discarded: Arc<Mutex<usize>>,
    fail: bool,
}

impl FfiAggregateFunction for Last {
    fn accumulate(
        &self,
        group: u64,
        rows: Vec<u8>,
        finish: bool,
    ) -> Result<Vec<u8>, FfiCallbackError> {
        let rows = arguments(&rows);
        self.calls.lock().push((rows.len(), finish));
        let mut groups = self.groups.lock();
        let last = groups.entry(group).or_default();
        if self.fail {
            return Err(FfiCallbackError::Failed {
                detail: "java.lang.IllegalStateException".into(),
            });
        }
        if let Some(row) = rows.into_iter().last() {
            *last = row;
        }
        if !finish {
            return Ok(Vec::new());
        }
        let last = groups.remove(&group).unwrap();
        Ok(answer(&[last.last().cloned()]))
    }

    fn discard(&self, group: u64) -> Result<(), FfiCallbackError> {
        self.groups.lock().remove(&group);
        *self.discarded.lock() += 1;
        Ok(())
    }
}

fn functions(scalar: &Scalar, last: &Last) -> Arc<FfiExtensions> {
    let e = FfiExtensions::new();
    e.add_scalar(
        DOUBLE.into(),
        1,
        1,
        FfiVolatility::Immutable,
        Box::new(scalar.clone()),
    )
    .unwrap();
    e.add_aggregate(
        LAST.into(),
        2,
        FfiVolatility::Volatile,
        Box::new(last.clone()),
    )
    .unwrap();
    e
}

fn with(extensions: Arc<FfiExtensions>) -> QueryOpts {
    QueryOpts {
        extensions: Some(extensions),
        ..qopts()
    }
}

fn numbers(n: usize) -> Arc<FfiDataset> {
    let ds = FfiDataset::memory(opts(BlankNodeMode::Dataset));
    let nt: String = (0..n)
        .map(|i| {
            format!("<urn:s{i:06}> <urn:v> \"{i}\"^^<http://www.w3.org/2001/XMLSchema#integer> .\n")
        })
        .collect();
    ds.load_bytes(nt.into_bytes(), "nt".into(), None, None)
        .unwrap();
    ds
}

fn select(ds: &FfiDataset, text: &str, options: QueryOpts) -> FfiResult<Solutions> {
    let q = ds.prepare_query(text.into(), options)?;
    let mut table = Vec::new();
    let first = q.execute(256)?;
    let mut out = rows(&first.batch, &mut table);
    let mut done = first.done;
    while !done {
        let b = q.next_batch(8192)?;
        if !b.batch.is_empty() {
            out.extend(rows(&b.batch, &mut table));
        }
        done = b.done;
    }
    Ok(out)
}

type Solutions = Vec<Vec<Option<Term>>>;

#[test]
fn a_function_crosses_once_per_batch() {
    let ds = numbers(10_000);
    let f = double();
    let out = select(
        &ds,
        "SELECT ?x ?y { ?s <urn:v> ?x BIND(<urn:test:double>(?x) AS ?y) }",
        with(functions(&f, &Last::default())),
    )
    .unwrap();
    assert_eq!(out.len(), 10_000);
    for row in &out {
        let [Some(Term::Literal(x)), Some(Term::Literal(y))] = row.as_slice() else {
            panic!("{row:?}")
        };
        let int = |l: &Literal| l.value().parse::<i64>().unwrap();
        assert_eq!(int(y), 2 * int(x));
    }
    let crossings = f.crossings.lock();
    assert_eq!(crossings.iter().sum::<usize>(), 10_000);
    assert!(crossings.len() <= 14, "{crossings:?}");
}

#[test]
fn errors_keep_their_kind() {
    let ds = numbers(3);
    let text = "SELECT ?y { ?s <urn:v> ?x BIND(COALESCE(<urn:test:double>(IF(?x = 1, 'a', ?x)), -1) AS ?y) } ORDER BY ?x";
    let out = select(&ds, text, with(functions(&double(), &Last::default()))).unwrap();
    let n = |i: i64| vec![Some(Literal::from(i).into())];
    assert_eq!(out, [n(0), n(-1), n(4)]);
    for (scalar, message) in [
        (
            Scalar::new(|_| {
                Err(FfiCallbackError::Failed {
                    detail: "java.lang.IllegalStateException".into(),
                })
            }),
            "java.lang.IllegalStateException",
        ),
        (Scalar::new(|_| Ok(Vec::new())), "cardinality"),
        (
            Scalar::new(|rows| Ok(vec![NONE; rows.len() + 5])),
            "cardinality",
        ),
        (Scalar::new(|_| Ok(vec![200])), "malformed batch"),
        (Scalar::new(|_| Ok(vec![DEFAULT_GRAPH])), "graph marker"),
    ] {
        let e = select(&ds, text, with(functions(&scalar, &Last::default()))).unwrap_err();
        assert_eq!(e.kind(), ErrorKind::Invalid);
        assert!(e.to_string().contains(message), "{e}");
    }
}

#[test]
fn an_aggregate_keeps_its_groups_and_releases_them() {
    let ds = numbers(2500);
    let last = Last::default();
    let out = select(
        &ds,
        "SELECT (AGG <urn:test:last>(?s, ?x) AS ?r) { ?s <urn:v> ?x }",
        with(functions(&double(), &last)),
    )
    .unwrap();
    assert_eq!(out, [[Some(Literal::from(2499).into())]]);
    assert_eq!(
        *last.calls.lock(),
        [(1024, false), (1024, false), (452, true)]
    );
    assert!(last.groups.lock().is_empty());
    assert_eq!(*last.discarded.lock(), 0);
    // An empty group crosses once, without rows.
    let last = Last::default();
    let out = select(
        &ds,
        "SELECT (AGG <urn:test:last>(?s, ?x) AS ?r) { ?s <urn:absent> ?x }",
        with(functions(&double(), &last)),
    )
    .unwrap();
    assert_eq!(out, [[None]]);
    assert_eq!(*last.calls.lock(), [(0, true)]);
    let failing = Last {
        fail: true,
        ..Default::default()
    };
    let e = select(
        &ds,
        "SELECT (AGG <urn:test:last>(?s, ?x) AS ?r) { ?s <urn:v> ?x }",
        with(functions(&double(), &failing)),
    )
    .unwrap_err();
    assert!(e.to_string().contains("IllegalStateException"), "{e}");
    assert!(failing.groups.lock().is_empty());
    assert_eq!(*failing.discarded.lock(), 1);
}

#[test]
fn blank_nodes_cross_with_the_labels_java_knows() {
    let ds = FfiDataset::memory(opts(BlankNodeMode::Dataset));
    let w = ds.begin_write(None, true).unwrap().unwrap();
    let mut b = Vec::new();
    op(
        &mut b,
        true,
        None,
        &bnode("jena"),
        &iri("p"),
        &Literal::from(1).into(),
    );
    w.apply(b).unwrap();
    w.commit().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let labels = seen.clone();
    let same = Scalar::new(move |rows| {
        labels.lock().push(rows[0][0].clone());
        Ok(answer(&[Some(rows[0][0].clone())]))
    });
    let out = select(
        &ds,
        "SELECT ?s ?y { ?s <http://ex.org/p> ?x BIND(<urn:test:double>(?s) AS ?y) FILTER(sameTerm(?s, ?y)) }",
        with(functions(&same, &Last::default())),
    )
    .unwrap();
    assert_eq!(*seen.lock(), [bnode("jena")]);
    assert_eq!(out, [[Some(bnode("jena")), Some(bnode("jena"))]]);
}

#[test]
fn a_failed_update_ends_its_transaction() {
    let ds = numbers(5);
    let w = ds.begin_write(None, true).unwrap().unwrap();
    w.update(
        "INSERT { ?s <urn:d> ?y } WHERE { ?s <urn:v> ?x BIND(<urn:test:double>(?x) AS ?y) }".into(),
        with(functions(&double(), &Last::default())),
    )
    .unwrap();
    let failing = Scalar::new(|_| {
        Err(FfiCallbackError::Failed {
            detail: "x.Y".into(),
        })
    });
    let e = w
        .update(
            "INSERT { ?s <urn:e> ?y } WHERE { ?s <urn:v> ?x BIND(<urn:test:double>(?x) AS ?y) }"
                .into(),
            with(functions(&failing, &Last::default())),
        )
        .err()
        .unwrap();
    assert!(e.to_string().contains("x.Y"), "{e}");
    assert!(w.commit().is_err());
    let d = NamedNode::new_unchecked("urn:d").into();
    assert_eq!(ds.count(pattern(G::Any, None, Some(&d), None)).unwrap(), 0);
}

/// The thread that sent the update holds the transaction's lock until the update ends.
#[test]
fn a_function_of_an_update_cannot_end_its_transaction() {
    let ds = numbers(2);
    let w = ds.begin_write(None, true).unwrap().unwrap();
    let refused = Arc::new(Mutex::new(Vec::new()));
    let (target, open, seen) = (ds.clone(), w.clone(), refused.clone());
    let f = Scalar::new(move |rows| {
        seen.lock().extend([
            target.check_callback().is_err(),
            open.commit().is_err(),
            !open.is_open(),
        ]);
        open.abort();
        Ok(vec![NONE; rows.len()])
    });
    let options = with(functions(&f, &Last::default()));
    let (done, ended) = std::sync::mpsc::channel();
    let update = w.clone();
    let caller = std::thread::spawn(move || {
        let text =
            "INSERT { ?s <urn:d> ?y } WHERE { ?s <urn:v> ?x BIND(<urn:test:double>(?x) AS ?y) }";
        let _ = done.send(update.update(text.into(), options).is_err());
    });
    let failed = ended
        .recv_timeout(std::time::Duration::from_secs(30))
        .expect("the function does not wait for its own update");
    caller.join().unwrap();
    assert!(failed);
    assert_eq!(*refused.lock(), [true; 3]);
    assert!(w.commit().is_err());
    // Outside a function the check refuses nothing, and the writer lock is free.
    ds.check_callback().unwrap();
    ds.begin_write(None, true).unwrap().unwrap().abort();
}

#[test]
fn registration_is_checked_at_once() {
    let e = functions(&double(), &Last::default());
    let add = |iri: &str, min, max| {
        e.add_scalar(
            iri.into(),
            min,
            max,
            FfiVolatility::Volatile,
            Box::new(double()),
        )
    };
    for (iri, min, max) in [
        (DOUBLE, 1, 1),
        (LAST, 1, 1),
        ("not an iri", 1, 1),
        ("urn:test:a", 2, 1),
        ("urn:test:a", 0, 129),
        ("http://www.w3.org/2001/XMLSchema#integer", 1, 1),
    ] {
        assert_eq!(add(iri, min, max).unwrap_err().kind(), ErrorKind::Invalid);
    }
    // A refused entry leaves the others usable, and a prepared query keeps its own.
    let ds = numbers(1);
    let q = ds
        .prepare_query(
            "SELECT (<urn:test:late>(1) AS ?y) {}".into(),
            with(e.clone()),
        )
        .unwrap();
    add("urn:test:late", 1, 1).unwrap();
    let first = q.execute(10).unwrap();
    assert_eq!(rows(&first.batch, &mut Vec::new()), [[None]]);
    assert_eq!(
        select(&ds, "SELECT (<urn:test:late>(1) AS ?y) {}", with(e.clone())).unwrap(),
        [[Some(Literal::from(2).into())]]
    );
}

#[test]
fn a_query_releases_its_functions_when_it_closes() {
    let probe = Arc::new(());
    let held = probe.clone();
    let f = Scalar::new(move |rows| {
        let _ = &held;
        Ok(vec![NONE; rows.len()])
    });
    let ds = numbers(1);
    let q = ds
        .prepare_query(
            "SELECT ?y { ?s <urn:v> ?x BIND(<urn:test:double>(?x) AS ?y) }".into(),
            with(functions(&f, &Last::default())),
        )
        .unwrap();
    drop(f);
    q.execute(10).unwrap();
    assert_eq!(Arc::strong_count(&probe), 2);
    drop(q);
    assert_eq!(Arc::strong_count(&probe), 1);
}

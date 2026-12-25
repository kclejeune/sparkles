use super::*;
use crate::BudgetKind;
use crate::access::{GraphAccess, GraphRule, Graphs};
use crate::algo::catalog::Catalog;
use crate::error::Error;
use crate::io::{RdfFormat, Source};
use crate::sparql::pool::QueryPool;
use crate::store::{Store, StoreOptions};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::Ordering;
use std::time::Duration;

fn store(data: &str) -> Store {
    let store = Store::in_memory(StoreOptions::default());
    store
        .load(&[Source::from_bytes(
            format!("@prefix ex: <http://ex/> .\n{data}").into_bytes(),
            RdfFormat::TriG,
            None,
        )])
        .unwrap();
    store
}

fn request(json: serde_json::Value) -> ExportRequest {
    ExportRequest::from_json(json).unwrap()
}

fn open(store: &Store, json: serde_json::Value, opts: &QueryOptions) -> Result<ProjectionExport> {
    let prefixes = [("ex".to_string(), "http://ex/".to_string())];
    ProjectionExport::open(store.snapshot(), &request(json), &prefixes, opts)
}

fn u32_at(b: &[u8], at: usize) -> usize {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap()) as usize
}

fn i64_at(b: &[u8], at: usize) -> usize {
    i64::from_le_bytes(b[at..at + 8].try_into().unwrap()) as usize
}

/// The position of field `i` of the table at `table`.
fn field(b: &[u8], table: usize, i: usize) -> Option<usize> {
    let vtable = table - u32_at(b, table);
    let u16_at = |at: usize| u16::from_le_bytes(b[at..at + 2].try_into().unwrap()) as usize;
    if 4 + 2 * i >= u16_at(vtable) {
        return None;
    }
    let offset = u16_at(vtable + 4 + 2 * i);
    (offset != 0).then_some(table + offset)
}

/// What the offset in field `i` points to.
fn target(b: &[u8], table: usize, i: usize) -> usize {
    let at = field(b, table, i).unwrap();
    at + u32_at(b, at)
}

fn text(b: &[u8], at: usize) -> String {
    String::from_utf8(b[at + 4..at + 4 + u32_at(b, at)].to_vec()).unwrap()
}

/// The tables that a vector of offsets points to.
fn tables(b: &[u8], at: usize) -> Vec<usize> {
    (0..u32_at(b, at))
        .map(|i| at + 4 + 4 * i)
        .map(|at| at + u32_at(b, at))
        .collect()
}

/// An Arrow IPC stream read back.
#[derive(Default)]
struct Read {
    metadata: BTreeMap<String, String>,
    columns: Vec<String>,
    /// the rows of each batch
    batches: Vec<usize>,
    /// the cells of each column: numbers as their four bytes, and text
    cells: Vec<Vec<Vec<u8>>>,
}

impl Read {
    fn numbers(&self, column: usize) -> Vec<u32> {
        self.cells[column]
            .iter()
            .map(|c| u32::from_le_bytes(c[..].try_into().unwrap()))
            .collect()
    }

    fn weights(&self) -> Vec<f32> {
        assert_eq!(self.columns[2], "weight");
        self.numbers(2).into_iter().map(f32::from_bits).collect()
    }

    fn names(&self) -> Vec<String> {
        self.cells[1]
            .iter()
            .map(|c| String::from_utf8(c.clone()).unwrap())
            .collect()
    }
}

fn read(mut b: &[u8]) -> Read {
    let mut out = Read::default();
    let mut kinds = Vec::new();
    loop {
        assert_eq!(b[..4], [0xff; 4]);
        let size = u32_at(b, 4);
        if size == 0 {
            assert_eq!(b.len(), 8, "nothing follows the end of the stream");
            return out;
        }
        assert_eq!((8 + size) % 64, 0);
        let (m, rest) = b[8..].split_at(size);
        let message = u32_at(m, 0);
        let header = target(m, message, 2);
        let body = field(m, message, 3).map_or(0, |at| i64_at(m, at));
        match m[field(m, message, 1).unwrap()] {
            1 => {
                for f in tables(m, target(m, header, 1)) {
                    out.columns.push(text(m, target(m, f, 0)));
                    kinds.push(m[field(m, f, 2).unwrap()]);
                    out.cells.push(Vec::new());
                }
                for kv in tables(m, target(m, header, 2)) {
                    let entry = (text(m, target(m, kv, 0)), text(m, target(m, kv, 1)));
                    out.metadata.insert(entry.0, entry.1);
                }
            }
            3 => {
                let rows = i64_at(m, field(m, header, 0).unwrap());
                let buffers = target(m, header, 2);
                let mut buffers = (0..u32_at(m, buffers)).map(|i| {
                    let at = buffers + 4 + 16 * i;
                    let (start, len) = (i64_at(m, at), i64_at(m, at + 8));
                    assert_eq!(start % 64, 0);
                    &rest[start..start + len]
                });
                for (kind, cells) in kinds.iter().zip(&mut out.cells) {
                    assert!(buffers.next().unwrap().is_empty(), "no validity bitmap");
                    let first = buffers.next().unwrap();
                    if *kind == 5 {
                        let text = buffers.next().unwrap();
                        assert_eq!(first.len(), 4 * (rows + 1));
                        assert_eq!(u32_at(first, 4 * rows), text.len());
                        cells.extend((0..rows).map(|i| {
                            text[u32_at(first, 4 * i)..u32_at(first, 4 * i + 4)].to_vec()
                        }));
                    } else {
                        assert_eq!(first.len(), 4 * rows);
                        cells.extend(first.chunks_exact(4).map(<[u8]>::to_vec));
                    }
                }
                assert!(buffers.next().is_none());
                out.batches.push(rows);
            }
            kind => panic!("message {kind}"),
        }
        b = &rest[body..];
    }
}

fn tables_of(export: &ProjectionExport) -> (Read, Read) {
    let [nodes, edges] = ExportTable::ALL.map(|table| {
        let mut bytes = Vec::new();
        let size = export.write_ipc(table, &mut bytes).unwrap();
        assert_eq!(size, bytes.len() as u64);
        let read = read(&bytes);
        assert_eq!(read.metadata["sparkles.table"], table.name());
        read
    });
    assert_eq!(nodes.columns, ["index", "node"]);
    assert_eq!(edges.columns[..2], ["src", "dst"]);
    assert_eq!(nodes.cells[0].len() as u64, export.info().nodes);
    assert_eq!(edges.cells[0].len() as u64, export.info().edges);
    assert!(
        nodes
            .numbers(0)
            .into_iter()
            .eq(0..export.info().nodes as u32)
    );
    (nodes, edges)
}

/// The edges of an export as local names, sorted.
fn edges(export: &ProjectionExport) -> Vec<String> {
    let (nodes, edges) = tables_of(export);
    let names = nodes.names();
    let name = |i: u32| {
        names[i as usize]
            .trim_start_matches("http://ex/")
            .to_string()
    };
    let ends = edges.numbers(0).into_iter().zip(edges.numbers(1));
    assert!(ends.clone().is_sorted());
    let mut out: Vec<String> = ends
        .enumerate()
        .map(|(row, (s, d))| {
            let weight = if export.info().weighted {
                format!(" {}", edges.weights()[row])
            } else {
                assert_eq!(edges.columns.len(), 2);
                String::new()
            };
            format!("{} {}{weight}", name(s), name(d))
        })
        .collect();
    out.sort();
    out
}

#[test]
fn directions_and_self_loops() {
    let s = store("ex:a ex:p ex:b . ex:c ex:q ex:c . ex:a a ex:T .");
    let opts = QueryOptions::default();
    let rows = |json| edges(&open(&s, json, &opts).unwrap());
    // without a projection every predicate but rdf:type is read, forward
    let all = open(&s, serde_json::json!({}), &opts).unwrap();
    assert_eq!(edges(&all), ["a b", "c c"]);
    assert_eq!(all.info().direction, "forward");
    assert!(!all.info().symmetric);
    assert_eq!(
        rows(serde_json::json!({"projection": {"direction": "backward"}})),
        ["b a", "c c"]
    );
    let both = serde_json::json!({"projection": {"direction": "undirected"}});
    assert!(open(&s, both.clone(), &opts).unwrap().info().symmetric);
    assert_eq!(rows(both), ["a b", "b a", "c c"]);
    // a predicate's own direction wins, and prefixed names are expanded
    assert_eq!(
        rows(serde_json::json!({"projection": {
            "predicates": [{"iri": "ex:p", "direction": "backward"}, "ex:q"]
        }})),
        ["b a", "c c"]
    );
}

#[test]
fn multiplicity_and_weights() {
    let s = store("ex:a ex:p ex:b {| ex:w 2 |} ; ex:q ex:b {| ex:w 3.5 |} . ex:b ex:p ex:c .");
    let opts = QueryOptions::default();
    let export = |aggregate: Option<&str>, weight: bool| {
        let mut def = serde_json::json!({"predicates": ["ex:p", "ex:q"]});
        if let Some(a) = aggregate {
            def["aggregate"] = a.into();
        }
        if weight {
            def["weight"] = "ex:w".into();
            def["defaultWeight"] = 0.5.into();
        }
        open(&s, serde_json::json!({"projection": def}), &opts).unwrap()
    };
    // parallel edges are rows of their own unless they are aggregated
    assert_eq!(edges(&export(None, false)), ["a b", "a b", "b c"]);
    assert_eq!(edges(&export(None, true)), ["a b 2", "a b 3.5", "b c 0.5"]);
    assert_eq!(edges(&export(Some("sum"), true)), ["a b 5.5", "b c 0.5"]);
    assert_eq!(edges(&export(Some("max"), true)), ["a b 3.5", "b c 0.5"]);
    assert_eq!(edges(&export(Some("count"), false)), ["a b 2", "b c 1"]);
    let (nodes, _) = tables_of(&export(Some("sum"), true));
    let m = &nodes.metadata;
    assert_eq!(m["sparkles.format"], "projection");
    assert_eq!(m["sparkles.version"], "1");
    assert_eq!(m["sparkles.commit"], s.snapshot().commit.to_string());
    assert_eq!(m["sparkles.nodes"], "3");
    assert_eq!(m["sparkles.edges"], "2");
    assert_eq!(m["sparkles.aggregate"], "sum");
    assert_eq!(m["sparkles.weighted"], "true");
    assert_eq!(m["sparkles.weight"], "http://ex/w");
    assert_eq!(m["sparkles.defaultWeight"], "0.5");
    assert!(!m.contains_key("sparkles.projection"));
    let def: ProjectionDef = serde_json::from_str(&m["sparkles.definition"]).unwrap();
    assert_eq!(def.predicates.unwrap()[1].iri, "http://ex/q");
}

#[test]
fn isolated_members_of_a_class_and_blank_nodes_are_nodes() {
    let s = store("ex:a a ex:N ; ex:p _:x . _:x a ex:N . ex:lone a ex:N . ex:a ex:p ex:out .");
    let export = open(
        &s,
        serde_json::json!({"projection": {"predicates": ["ex:p"], "nodeClasses": ["ex:N"]}}),
        &QueryOptions::default(),
    )
    .unwrap();
    let (nodes, edges) = tables_of(&export);
    let names = nodes.names();
    let blank: Vec<_> = names.iter().filter(|n| n.starts_with("_:")).collect();
    assert_eq!(blank.len(), 1);
    assert!(crate::store::parse_bnode_label(&blank[0][2..]).is_some());
    let iris: BTreeSet<&str> = names
        .iter()
        .filter(|n| !n.starts_with("_:"))
        .map(String::as_str)
        .collect();
    assert_eq!(iris, BTreeSet::from(["http://ex/a", "http://ex/lone"]));
    assert_eq!(edges.cells[0].len(), 1);
    assert_eq!(&names[edges.numbers(1)[0] as usize], blank[0]);
}

#[test]
fn a_named_projection_is_resolved_and_an_unknown_one_refused() {
    let s = store("ex:a ex:p ex:b . ex:a ex:q ex:c .");
    let catalog = Catalog::memory();
    let def = ProjectionDef::from_json(serde_json::json!({"predicates": ["http://ex/p"]})).unwrap();
    catalog.put("links", def, None, None).unwrap();
    let opts = QueryOptions {
        algo_projections: Some(Arc::new(catalog)),
        ..Default::default()
    };
    let export = open(&s, serde_json::json!({"projection": "links"}), &opts).unwrap();
    assert_eq!(edges(&export), ["a b"]);
    assert_eq!(export.info().projection.as_deref(), Some("links"));
    let refused = open(&s, serde_json::json!({"projection": "other"}), &opts);
    assert!(matches!(refused, Err(Error::Invalid(m)) if m.contains("'other'")));
    assert!(ExportRequest::from_json(serde_json::json!({"algorithm": "wcc"})).is_err());
    assert!(ExportTable::from_name("triples").is_err());
}

#[test]
fn only_the_graphs_the_caller_reads_are_exported() {
    let s = store("ex:a ex:p ex:b . ex:g1 { ex:c ex:p ex:d . } ex:g2 { ex:e ex:p ex:f . }");
    let all = QueryOptions::default();
    let only = QueryOptions {
        graphs: Some(Arc::new(GraphAccess::graphs(
            Graphs::Only(GraphRule::new(["http://ex/g1"], &[])),
            Graphs::none(),
        ))),
        ..Default::default()
    };
    let rows = |graph: Option<&str>, opts: &QueryOptions| {
        let json = graph.map_or(serde_json::json!({}), |g| serde_json::json!({"graph": g}));
        let export = open(&s, json, opts).unwrap();
        assert_eq!(export.info().graph.is_some(), graph.is_some());
        edges(&export)
    };
    assert_eq!(rows(None, &all), ["a b"]);
    assert_eq!(rows(Some("ex:g2"), &all), ["e f"]);
    assert_eq!(rows(Some("ex:g1"), &only), ["c d"]);
    // a graph that the caller may not read answers like one that does not exist
    assert_eq!(rows(None, &only), [""; 0]);
    assert_eq!(rows(Some("ex:g2"), &only), [""; 0]);
    assert_eq!(rows(Some("ex:none"), &all), [""; 0]);
}

#[test]
fn an_empty_export_keeps_its_columns() {
    let s = store("ex:a a ex:T .");
    for (projection, columns) in [
        (serde_json::json!({}), 2),
        (serde_json::json!({"weight": "ex:w"}), 3),
        (serde_json::json!({"aggregate": "count"}), 3),
    ] {
        for graph in [None, Some("ex:none")] {
            let mut json = serde_json::json!({"projection": projection});
            if let Some(g) = graph {
                json["graph"] = g.into();
            }
            let export = open(&s, json, &QueryOptions::default()).unwrap();
            let (nodes, edges) = tables_of(&export);
            assert!(nodes.batches.is_empty() && edges.batches.is_empty());
            assert_eq!(edges.columns.len(), columns);
        }
    }
}

/// A star of `leaves` edges whose leaves have names of about `width` bytes.
fn star(leaves: usize, width: usize) -> Store {
    let pad = "x".repeat(width);
    let data: String = (0..leaves)
        .map(|i| format!("ex:hub ex:p <http://ex/{pad}{i}> .\n"))
        .collect();
    store(&data)
}

#[test]
fn batches_split_rows_and_edges_of_one_node() {
    let leaves = BATCH_ROWS + 10;
    let s = star(leaves, 1);
    let export = open(&s, serde_json::json!({}), &QueryOptions::default()).unwrap();
    let (nodes, edges) = tables_of(&export);
    assert_eq!(nodes.batches, [BATCH_ROWS, 11]);
    assert_eq!(edges.batches, [BATCH_ROWS, 10]);
    let hub = nodes
        .names()
        .iter()
        .position(|n| n == "http://ex/hub")
        .unwrap() as u32;
    assert!(edges.numbers(0).iter().all(|&s| s == hub));
    let leaves_seen: BTreeSet<u32> = edges.numbers(1).into_iter().collect();
    assert_eq!(leaves_seen.len(), leaves);
    assert!(!leaves_seen.contains(&hub));
}

#[test]
fn a_table_larger_than_the_budget_is_streamed_within_it() {
    const LIMIT: u64 = 16 << 20;
    let s = star(60_000, 400);
    let pool = QueryPool::new(1 << 30);
    let grant = Arc::new(pool.empty_grant());
    let opts = QueryOptions {
        max_memory_bytes: Some(LIMIT),
        grant: Some(grant.clone()),
        ..Default::default()
    };
    let export = open(&s, serde_json::json!({}), &opts).unwrap();
    assert!(grant.used() > 0, "the projection is charged");
    let mut out = std::io::sink();
    let size = export.write_ipc(ExportTable::Nodes, &mut out).unwrap();
    assert!(size > LIMIT, "{size}");
    // a batch that a reader keeps stays charged after the export is gone
    let batch = export
        .next_batch(&mut BatchCursor::new(ExportTable::Edges))
        .unwrap()
        .unwrap();
    drop(export);
    assert!(grant.used() >= batch.as_ref().len() as u64);
    drop(batch);
    assert_eq!(grant.used(), 0);
}

#[test]
fn a_small_budget_refuses_the_projection() {
    let s = star(1000, 1);
    let opts = QueryOptions {
        max_memory_bytes: Some(4096),
        ..Default::default()
    };
    let refused = open(&s, serde_json::json!({}), &opts);
    assert!(
        matches!(&refused, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory),
        "{:?}",
        refused.err()
    );
}

#[test]
fn cancellation_and_the_deadline_stop_the_export() {
    let s = star(10, 1);
    let opts = QueryOptions {
        timeout: Some(Duration::from_secs(3600)),
        ..Default::default()
    };
    let export = open(&s, serde_json::json!({}), &opts).unwrap();
    assert!(export.deadline().is_some());
    let mut cursor = BatchCursor::new(ExportTable::Edges);
    export.cancellation_token().store(true, Ordering::SeqCst);
    assert!(matches!(
        export.next_batch(&mut cursor),
        Err(Error::Cancelled)
    ));
    assert!(matches!(
        export.write_ipc(ExportTable::Nodes, &mut Vec::new()),
        Err(Error::Cancelled)
    ));
    let late = QueryOptions {
        timeout: Some(Duration::ZERO),
        ..Default::default()
    };
    assert!(matches!(
        open(&s, serde_json::json!({}), &late),
        Err(Error::Timeout)
    ));
}

#[test]
fn an_export_keeps_reading_its_own_commit() {
    let s = store("ex:a ex:p ex:b .");
    let export = open(&s, serde_json::json!({}), &QueryOptions::default()).unwrap();
    let commit = export.info().commit;
    crate::sparql::update::update(
        &s,
        "INSERT DATA { <http://ex/b> <http://ex/p> <http://ex/c> }",
        &QueryOptions::default(),
    )
    .unwrap();
    assert_eq!(edges(&export), ["a b"]);
    let later = open(&s, serde_json::json!({}), &QueryOptions::default()).unwrap();
    assert_eq!(edges(&later), ["a b", "b c"]);
    assert!(later.info().commit > commit);
}

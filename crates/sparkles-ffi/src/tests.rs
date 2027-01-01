use super::*;
use crate::encode::{DEFAULT_GRAPH, Item, NONE, OP_ADD, OP_DELETE, UNION_GRAPH, write_term};
use oxrdf::{BlankNode, Literal};

mod extensions;

fn opts(mode: BlankNodeMode) -> DatasetOptions {
    DatasetOptions {
        blank_node_labels: mode,
        read_only: false,
        term_cache_size: 1000,
    }
}

/// One indivisible result row larger than the normal 1 MiB batch limit.
pub(crate) fn oversized_select_dataset() -> Arc<FfiDataset> {
    let ds = FfiDataset::memory(opts(BlankNodeMode::Dataset));
    let nt = format!(r#"<urn:s> <urn:p> "{}" ."#, "x".repeat(2 << 20));
    ds.load_bytes(nt.into_bytes(), "nt".into(), None, None)
        .unwrap();
    ds
}

fn qopts() -> QueryOpts {
    QueryOpts {
        base_iri: None,
        union_default_graph: None,
        include_inferred: Some(false),
        inference: None,
        timeout_ms: None,
        max_rows: None,
        max_memory_bytes: None,
        max_rows_produced: None,
        allow_service: false,
        allow_private_network: true,
        binding_names: Vec::new(),
        binding_values: Vec::new(),
        no_cache: false,
        aggregate_errors: None,
        extensions: None,
    }
}

fn iri(s: &str) -> Term {
    NamedNode::new_unchecked(format!("http://ex.org/{s}")).into()
}

fn bnode(l: &str) -> Term {
    BlankNode::new_unchecked(l).into()
}

/// A graph position: `None` is the default graph.
fn quad_items(buf: &mut Vec<u8>, g: Option<&Term>, s: &Term, p: &Term, o: &Term) {
    match g {
        None => buf.push(DEFAULT_GRAPH),
        Some(g) => write_term(buf, g, &|_| None),
    }
    for t in [s, p, o] {
        write_term(buf, t, &|_| None);
    }
}

fn op(buf: &mut Vec<u8>, add: bool, g: Option<&Term>, s: &Term, p: &Term, o: &Term) {
    buf.push(if add { OP_ADD } else { OP_DELETE });
    quad_items(buf, g, s, p, o);
}

/// A pattern: `None` items are wildcards; the graph is any, the default, the union or a
/// term.
#[derive(Clone, Copy)]
enum G<'a> {
    Any,
    Default,
    Union,
    Named(&'a Term),
}

fn pattern(g: G<'_>, s: Option<&Term>, p: Option<&Term>, o: Option<&Term>) -> Vec<u8> {
    let mut b = Vec::new();
    match g {
        G::Any => b.push(NONE),
        G::Default => b.push(DEFAULT_GRAPH),
        G::Union => b.push(UNION_GRAPH),
        G::Named(t) => write_term(&mut b, t, &|_| None),
    }
    for t in [s, p, o] {
        match t {
            None => b.push(NONE),
            Some(t) => write_term(&mut b, t, &|_| None),
        }
    }
    b
}

/// Decode a row batch with a running term table.
fn rows(batch: &[u8], table: &mut Vec<Option<Term>>) -> Vec<Vec<Option<Term>>> {
    let none = |_: &str| None;
    assert_eq!(batch[0], encode::ENCODING_VERSION as u8);
    if batch[1] & encode::FLAG_RESTART != 0 {
        table.clear();
    }
    let n = u32::from_le_bytes(batch[2..6].try_into().unwrap()) as usize;
    let mut r = Reader::new(&batch[6..], &none);
    for _ in 0..n {
        table.push(match r.item().unwrap() {
            Item::Term(t) => Some(t),
            Item::DefaultGraph => None,
            i => panic!("{i:?}"),
        });
    }
    // the reader consumed the terms; find where the rows start
    let consumed = 6 + r.position();
    let rows = u32::from_le_bytes(batch[consumed..consumed + 4].try_into().unwrap()) as usize;
    let cols = u16::from_le_bytes(batch[consumed + 4..consumed + 6].try_into().unwrap()) as usize;
    let mut out = Vec::new();
    let mut at = consumed + 6;
    for _ in 0..rows {
        let mut row = Vec::new();
        for _ in 0..cols {
            let c = u32::from_le_bytes(batch[at..at + 4].try_into().unwrap()) as usize;
            at += 4;
            row.push(if c == 0 { None } else { table[c - 1].clone() });
        }
        out.push(row);
    }
    assert_eq!(at, batch.len());
    out
}

fn find_all(ds: &FfiDataset, pat: &[u8]) -> Vec<Vec<Option<Term>>> {
    let mut table = Vec::new();
    let f = ds.find(pat.to_vec(), 2).unwrap();
    let mut out = rows(&f.batch, &mut table);
    if let Some(c) = f.cursor {
        loop {
            let b = c.next_batch(3).unwrap();
            out.extend(rows(&b.batch, &mut table));
            if b.done {
                break;
            }
        }
    }
    out
}

#[test]
fn recycle_releases_snapshot_and_only_reuses_unique_owners() {
    let ds = FfiDataset::memory(opts(BlankNodeMode::Dataset));
    let original = ds.begin_read();
    FfiReadTxn::recycle(original.clone());
    assert!(ds.inner.idle_read.lock().is_none());
    let addr = Arc::as_ptr(&original);
    let other = ds.begin_read();
    let old_seq = other.commit_seq();
    FfiReadTxn::recycle(original);
    assert!(ds.inner.idle_read.lock().as_ref().unwrap().pin.is_none());
    ds.load_bytes(
        b"<urn:s> <urn:p> <urn:o> .".to_vec(),
        "nt".into(),
        None,
        None,
    )
    .unwrap();
    let fresh = ds.begin_read();
    assert_eq!(Arc::as_ptr(&fresh), addr);
    assert!(fresh.commit_seq() > old_seq);
    assert_eq!(other.commit_seq(), old_seq);
    assert_eq!(other.count(pattern(G::Any, None, None, None)).unwrap(), 0);
}

#[test]
fn one_shot_star_is_bounded_and_snapshot_local() {
    let ds = FfiDataset::memory(opts(BlankNodeMode::Dataset));
    let old = ds.begin_read();
    let (s, p, q) = (iri("s"), iri("p"), iri("q"));
    let w = ds.begin_write(None, true).unwrap().unwrap();
    let mut b = Vec::new();
    for i in 0..3 {
        op(&mut b, true, None, &s, &p, &Literal::from(i).into());
        op(&mut b, true, None, &s, &q, &Literal::from(i).into());
    }
    w.apply(b).unwrap();
    w.commit().unwrap();
    let mut request = pattern(G::Default, Some(&s), Some(&p), None);
    request.extend(pattern(G::Default, Some(&s), Some(&q), None));
    let labels = ds.inner.labels();
    let t = ds.begin_read();
    let reader = t.reader(&labels);
    let result = reader.execute_one_shot(&request).unwrap().unwrap();
    let answers = rows(&result, &mut Vec::new());
    assert_eq!(answers.len(), 9);
    assert_eq!(
        answers
            .iter()
            .collect::<std::collections::HashSet<_>>()
            .len(),
        9
    );
    let empty = old
        .reader(&labels)
        .execute_one_shot(&request)
        .unwrap()
        .unwrap();
    assert!(rows(&empty, &mut Vec::new()).is_empty());
    assert!(
        reader
            .execute_one_shot(&request.repeat(2))
            .unwrap()
            .is_none()
    );
    let any = pattern(G::Any, Some(&s), Some(&q), None);
    assert!(reader.execute_one_shot(&any).unwrap().is_none());
    let ground = pattern(
        G::Default,
        Some(&s),
        Some(&p),
        Some(&Literal::from(1).into()),
    );
    let one = reader.execute_one_shot(&ground).unwrap().unwrap();
    assert_eq!(
        rows(&one, &mut Vec::new()),
        vec![Vec::<Option<Term>>::new()]
    );
}

#[test]
fn write_read_and_query() {
    let ds = FfiDataset::memory(opts(BlankNodeMode::Dataset));
    let g = iri("g");
    let w = ds.begin_write(None, true).unwrap().unwrap();
    let mut b = Vec::new();
    for i in 0..10 {
        op(
            &mut b,
            true,
            None,
            &iri(&format!("s{i}")),
            &iri("p"),
            &Literal::from(i).into(),
        );
    }
    op(
        &mut b,
        true,
        Some(&g),
        &iri("s0"),
        &iri("p"),
        &Literal::from(0).into(),
    );
    op(&mut b, true, Some(&g), &iri("s1"), &iri("q"), &iri("o"));
    let st = w.apply(b).unwrap();
    assert_eq!((st.inserted, st.deleted), (12, 0));
    // the transaction sees its changes; the dataset does not until the commit
    assert_eq!(w.count(pattern(G::Any, None, None, None)).unwrap(), 12);
    assert_eq!(ds.count(pattern(G::Any, None, None, None)).unwrap(), 0);
    let q = w
        .prepare_query("SELECT (COUNT(*) AS ?n) { ?s ?p ?o }".into(), qopts())
        .unwrap();
    let e = q.execute(10).unwrap();
    assert_eq!(e.variables, vec!["n".to_string()]);
    assert_eq!(
        rows(&e.batch, &mut Vec::new()),
        vec![vec![Some(Literal::from(10).into())]]
    );
    let r = w.commit().unwrap();
    assert!(r.committed);
    assert_eq!(r.commit.inserted, 12);
    assert_eq!(ds.head_commit().seq, r.commit.seq);

    // find in small batches, the graph first and the default graph as its own tag
    let all = find_all(&ds, &pattern(G::Any, None, None, None));
    assert_eq!(all.len(), 12);
    assert_eq!(all.iter().filter(|r| r[0].is_none()).count(), 10);
    assert_eq!(
        find_all(&ds, &pattern(G::Named(&g), None, None, None)).len(),
        2
    );
    assert_eq!(
        find_all(&ds, &pattern(G::Default, None, None, None)).len(),
        10
    );
    // the union graph removes the duplicate triple of the named graphs only
    assert_eq!(find_all(&ds, &pattern(G::Union, None, None, None)).len(), 2);
    assert_eq!(
        find_all(&ds, &pattern(G::Any, Some(&iri("s0")), None, None)).len(),
        2
    );
    // a literal subject matches nothing
    let lit: Term = Literal::from(1).into();
    assert!(find_all(&ds, &pattern(G::Any, Some(&lit), None, None)).is_empty());
    let one = ds
        .find(pattern(G::Any, Some(&iri("s9")), None, None), 64)
        .unwrap();
    assert!(one.cursor.is_none());
    let mut quad = Vec::new();
    quad_items(&mut quad, Some(&g), &iri("s1"), &iri("q"), &iri("o"));
    assert!(ds.contains(quad).unwrap());
    assert!(
        ds.contains(pattern(G::Named(&g), None, None, None))
            .unwrap()
    );
    assert!(ds.contains(pattern(G::Union, None, None, None)).unwrap());
    // A union existence check must ignore triples found only in the default graph.
    assert!(
        ds.contains(pattern(G::Any, Some(&iri("s9")), None, None))
            .unwrap()
    );
    assert!(
        !ds.contains(pattern(G::Union, Some(&iri("s9")), None, None))
            .unwrap()
    );
    assert!(
        !ds.contains(pattern(G::Any, Some(&iri("missing")), None, None))
            .unwrap()
    );
    assert!(
        !ds.contains(pattern(G::Any, Some(&lit), None, None))
            .unwrap()
    );
    assert_eq!(
        rows(&ds.graph_names().unwrap(), &mut Vec::new()),
        vec![vec![Some(g.clone())]]
    );

    // a read transaction keeps its snapshot
    let rt = ds.begin_read();
    let w = ds.begin_write(None, true).unwrap().unwrap();
    assert_eq!(
        w.remove_matching(pattern(G::Default, None, None, None))
            .unwrap(),
        10
    );
    w.commit().unwrap();
    assert_eq!(rt.count(pattern(G::Any, None, None, None)).unwrap(), 12);
    assert_eq!(ds.count(pattern(G::Any, None, None, None)).unwrap(), 2);
    assert!(rt.contains(pattern(G::Default, None, None, None)).unwrap());
    assert!(!ds.contains(pattern(G::Default, None, None, None)).unwrap());
}

/// A probe's graph and its subject, predicate and object, each `None` for any.
type Probe<'a> = (G<'a>, Option<&'a Term>, Option<&'a Term>, Option<&'a Term>);

/// Patterns one after another in one batch, as the JVM's writer sends a batch of probes:
/// a term is written in full once and as a repeat of its position after that.
fn probes(patterns: &[Probe<'_>]) -> Vec<u8> {
    let mut b = Vec::new();
    let mut seen: Vec<Term> = Vec::new();
    let mut term = |b: &mut Vec<u8>, t: &Term| match seen.iter().position(|s| s == t) {
        Some(i) => {
            assert!(i < 128, "the test writes a repeat's position in one byte");
            b.extend([crate::encode::REPEAT, i as u8]);
        }
        None => {
            write_term(b, t, &|_| None);
            seen.push(t.clone());
        }
    };
    for (g, s, p, o) in patterns {
        match g {
            G::Any => b.push(NONE),
            G::Default => b.push(DEFAULT_GRAPH),
            G::Union => b.push(UNION_GRAPH),
            G::Named(t) => term(&mut b, t),
        }
        for t in [s, p, o] {
            match t {
                None => b.push(NONE),
                Some(t) => term(&mut b, t),
            }
        }
    }
    b
}

/// `contains_all` answers each pattern of a batch as `contains` answers it alone, on the
/// head, in a read transaction and in a write transaction's view, whether a term is
/// written in full or as a repeat.
#[test]
fn contains_all_answers_each_pattern_as_contains_does() {
    let ds = FfiDataset::memory(opts(BlankNodeMode::Dataset));
    let g = iri("g");
    let x = bnode("jena-made-1");
    let lit: Term = Literal::from(1).into();
    let tagged: Term = Literal::new_language_tagged_literal_unchecked("chat", "fr").into();
    let triple: Term = oxrdf::Triple::new(
        NamedNode::new_unchecked("http://ex.org/s0"),
        NamedNode::new_unchecked("http://ex.org/p"),
        lit.clone(),
    )
    .into();
    let w = ds.begin_write(None, true).unwrap().unwrap();
    let mut b = Vec::new();
    op(&mut b, true, None, &iri("s0"), &iri("p"), &lit);
    op(&mut b, true, None, &iri("s1"), &iri("p"), &tagged);
    op(&mut b, true, Some(&g), &iri("s0"), &iri("p"), &lit);
    op(&mut b, true, Some(&g), &x, &iri("q"), &iri("o"));
    op(&mut b, true, Some(&g), &iri("s1"), &iri("q"), &triple);
    op(&mut b, true, Some(&x), &iri("s2"), &iri("p"), &iri("o"));
    w.apply(b).unwrap();
    w.commit().unwrap();

    let default_iri: Term = NamedNode::new_unchecked(crate::encode::DEFAULT_GRAPH_IRI).into();
    let union_iri: Term = NamedNode::new_unchecked(crate::encode::UNION_GRAPH_IRI).into();
    let (s0, s1, s2, p, q, o) = (
        iri("s0"),
        iri("s1"),
        iri("s2"),
        iri("p"),
        iri("q"),
        iri("o"),
    );
    let missing = iri("missing");
    let patterns = [
        // quads that are there, in each kind of graph and with each kind of term
        (G::Default, Some(&s0), Some(&p), Some(&lit)),
        (G::Default, Some(&s1), Some(&p), Some(&tagged)),
        (G::Named(&g), Some(&s0), Some(&p), Some(&lit)),
        (G::Named(&g), Some(&x), Some(&q), Some(&o)),
        (G::Named(&g), Some(&s1), Some(&q), Some(&triple)),
        (G::Named(&x), Some(&s2), Some(&p), Some(&o)),
        (G::Named(&default_iri), Some(&s0), Some(&p), Some(&lit)),
        (G::Named(&union_iri), Some(&s1), Some(&q), Some(&triple)),
        (G::Union, Some(&s0), Some(&p), Some(&lit)),
        (G::Any, Some(&s1), Some(&p), Some(&tagged)),
        // quads that are not: the other graph, and a term the dataset does not know in
        // each position
        (G::Named(&g), Some(&s1), Some(&p), Some(&tagged)),
        (G::Default, Some(&x), Some(&q), Some(&o)),
        (G::Union, Some(&s1), Some(&p), Some(&tagged)),
        (G::Named(&missing), Some(&s0), Some(&p), Some(&lit)),
        (G::Default, Some(&missing), Some(&p), Some(&lit)),
        (G::Default, Some(&s0), Some(&missing), Some(&lit)),
        (G::Default, Some(&s0), Some(&p), Some(&missing)),
        (G::Named(&g), Some(&bnode("unknown")), Some(&q), Some(&o)),
        // terms of a kind that cannot be in their position
        (G::Default, Some(&lit), Some(&p), Some(&lit)),
        (G::Default, Some(&s0), Some(&lit), Some(&lit)),
        (G::Default, Some(&s0), Some(&x), Some(&lit)),
        (G::Named(&lit), Some(&s0), Some(&p), Some(&lit)),
        // patterns with wildcards
        (G::Any, None, None, None),
        (G::Named(&g), None, Some(&q), None),
        (G::Union, Some(&s2), None, None),
        (G::Default, Some(&s2), None, None),
        (G::Any, Some(&missing), None, None),
        // a repeat of the first quad
        (G::Default, Some(&s0), Some(&p), Some(&lit)),
    ];
    let batch = probes(&patterns);
    let alone = |contains: &dyn Fn(Vec<u8>) -> bool| -> Vec<u8> {
        patterns
            .iter()
            .map(|(g, s, p, o)| {
                let g = match g {
                    G::Any => G::Any,
                    G::Default => G::Default,
                    G::Union => G::Union,
                    G::Named(t) => G::Named(t),
                };
                u8::from(contains(pattern(g, *s, *p, *o)))
            })
            .collect()
    };
    let expected = alone(&|pat| ds.contains(pat).unwrap());
    // `contains` and `find` look a pattern of IRIs and untagged literals up where it lies
    // in the batch, and `count` decodes its terms first
    assert_eq!(alone(&|pat| ds.count(pat).unwrap() > 0), expected);
    assert_eq!(alone(&|pat| !find_all(&ds, &pat).is_empty()), expected);
    // the answer that comes with the ids, and the one that the ids then give
    let by_ids = alone(&|pat| {
        let snap = ds.head();
        let labels = ds.inner.labels();
        let mut kept = [0i64; 6];
        let answer = ds
            .reader(&snap, &labels)
            .resolve_terms(&pat, &mut kept)
            .unwrap();
        let [uid, added, ids @ ..] = kept.map(|v| v as u64);
        let ids = ids.map(sparkles::id::Id);
        let again = crate::read::contains_terms(&snap, uid, added, &ids).unwrap();
        assert_eq!(again, (uid != 0).then_some(answer));
        // the ids of another generation say nothing
        let other = crate::read::contains_terms(&snap, uid + 1, added, &ids).unwrap();
        assert_eq!(other, None);
        answer
    });
    assert_eq!(by_ids, expected);
    assert_eq!(ds.contains_all(batch.clone()).unwrap(), expected);
    assert_eq!(
        expected,
        [
            1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 0, 0, 1
        ]
    );
    assert_eq!(ds.contains_all(Vec::new()).unwrap(), Vec::<u8>::new());
    // enough quads that the lookups are sorted, between patterns that are not looked up
    assert_eq!(
        ds.contains_all(probes(&patterns.repeat(8))).unwrap(),
        expected.repeat(8)
    );

    // a read transaction answers from its snapshot, and a write transaction from its view
    let rt = ds.begin_read();
    let w = ds.begin_write(None, true).unwrap().unwrap();
    assert_eq!(
        w.remove_matching(pattern(G::Default, None, None, None))
            .unwrap(),
        2
    );
    let in_write = alone(&|pat| w.contains(pat).unwrap());
    assert_ne!(in_write, expected);
    assert_eq!(w.contains_all(batch.clone()).unwrap(), in_write);
    assert_eq!(rt.contains_all(batch.clone()).unwrap(), expected);
    assert_eq!(ds.contains_all(batch.clone()).unwrap(), expected);
    w.commit().unwrap();
    assert_eq!(rt.contains_all(batch.clone()).unwrap(), expected);
    assert_eq!(ds.contains_all(batch.clone()).unwrap(), in_write);

    // a batch that ends inside a pattern, and a repeat of a term that is not there
    let mut cut = batch.clone();
    cut.pop();
    assert!(ds.contains_all(cut).is_err());
    assert!(ds.contains_all(vec![DEFAULT_GRAPH]).is_err());
    assert!(
        ds.contains_all(vec![crate::encode::REPEAT, 0, NONE, NONE, NONE])
            .is_err()
    );
    // A repeat whose position is 2^64, written in ten bytes, names no term. It must not
    // be read as position 0 with the upper bits dropped.
    let mut overlong = Vec::new();
    quad_items(&mut overlong, None, &s0, &p, &lit);
    let first = overlong.len();
    overlong.push(DEFAULT_GRAPH);
    overlong.push(crate::encode::REPEAT);
    overlong.extend([0x80; 9]);
    overlong.push(0x02);
    overlong.extend([crate::encode::REPEAT, 1, crate::encode::REPEAT, 2]);
    assert!(ds.contains_all(overlong.clone()).is_err());
    // the same batch with the position written in one byte is two probes
    overlong.splice(first + 2..first + 12, [0]);
    assert_eq!(ds.contains_all(overlong).unwrap(), vec![0, 0]);
}

#[test]
fn blank_node_labels() {
    for mode in [BlankNodeMode::Dataset, BlankNodeMode::Transaction] {
        let ds = FfiDataset::memory(opts(mode));
        let x = bnode("jena-made-1");
        let w = ds.begin_write(None, true).unwrap().unwrap();
        let mut b = Vec::new();
        op(&mut b, true, None, &x, &iri("p"), &iri("o"));
        op(&mut b, true, None, &x, &iri("q"), &iri("o"));
        w.apply(b).unwrap();
        // in the transaction, the label names the node it made, and reads return it
        let found = w.find(pattern(G::Any, Some(&x), None, None), 10).unwrap();
        let r = rows(&found.batch, &mut Vec::new());
        assert_eq!(r.len(), 2);
        assert_eq!(r[0][1], Some(x.clone()));
        w.commit().unwrap();
        let later = find_all(&ds, &pattern(G::Any, Some(&x), None, None));
        match mode {
            BlankNodeMode::Dataset => {
                assert_eq!(later.len(), 2);
                assert_eq!(later[0][1], Some(x.clone()));
                assert_eq!(ds.label_count(), 1);
            }
            BlankNodeMode::Transaction => {
                assert!(later.is_empty());
                // the node is there with its stored label
                let all = find_all(&ds, &pattern(G::Any, None, Some(&iri("p")), None));
                let Some(Term::BlankNode(stored)) = &all[0][1] else {
                    panic!("{all:?}")
                };
                assert!(stored.as_str().starts_with('b'));
                // which names it
                let s: Term = stored.clone().into();
                assert_eq!(
                    find_all(&ds, &pattern(G::Any, Some(&s), None, None)).len(),
                    2
                );
            }
        }
        // an aborted transaction leaves no label behind
        let w = ds.begin_write(None, true).unwrap().unwrap();
        let mut b = Vec::new();
        op(&mut b, true, None, &bnode("gone"), &iri("p"), &iri("o"));
        w.apply(b).unwrap();
        w.abort();
        assert!(find_all(&ds, &pattern(G::Any, Some(&bnode("gone")), None, None)).is_empty());
    }
}

#[test]
fn promotion_and_failures() {
    let ds = FfiDataset::memory(opts(BlankNodeMode::Dataset));
    let rt = ds.begin_read();
    let base = rt.commit_seq();
    // another writer commits a change
    let w = ds.begin_write(None, true).unwrap().unwrap();
    let mut b = Vec::new();
    op(&mut b, true, None, &iri("a"), &iri("p"), &iri("o"));
    w.apply(b).unwrap();
    w.commit().unwrap();
    assert!(ds.begin_write(Some(base), true).unwrap().is_none());
    let now = ds.begin_read().commit_seq();
    let w = ds.begin_write(Some(now), true).unwrap().unwrap();
    // a syntax error leaves the transaction usable; another failure aborts it
    assert_eq!(
        w.update("NOT SPARQL".into(), qopts()).unwrap_err().kind(),
        ErrorKind::SparqlSyntax
    );
    let st = w
        .update(
            "INSERT DATA { <http://ex.org/b> <http://ex.org/p> 1 }".into(),
            qopts(),
        )
        .unwrap();
    assert_eq!(st.inserted, 1);
    assert!(w.is_open());
    assert!(
        w.update("LOAD <file:///does/not/exist.ttl>".into(), qopts())
            .is_err()
    );
    assert!(!w.is_open());
    assert_eq!(w.commit().unwrap_err().kind(), ErrorKind::TransactionEnded);
    assert_eq!(ds.count(pattern(G::Any, None, None, None)).unwrap(), 1);
    // the lock was released
    ds.begin_write(None, true).unwrap().unwrap().abort();
}

#[test]
fn queries_and_cancellation() {
    let ds = FfiDataset::memory(opts(BlankNodeMode::Dataset));
    ds.load_bytes(
        b"<http://ex.org/g> { <http://ex.org/a> <http://ex.org/p> 1 } <http://ex.org/b> <http://ex.org/p> 2 .".to_vec(),
        "application/trig".into(),
        None,
        None,
    )
    .unwrap();
    let run = |text: &str, o: QueryOpts| {
        let q = ds.prepare_query(text.into(), o).unwrap();
        let e = q.execute(1).unwrap();
        let mut table = Vec::new();
        let mut out = rows(&e.batch, &mut table);
        let mut done = e.done;
        while !done {
            let b = q.next_batch(1).unwrap();
            out.extend(rows(&b.batch, &mut table));
            done = b.done;
        }
        (e, out)
    };
    let (_, r) = run("SELECT ?s ?o { ?s ?p ?o } ORDER BY ?o", qopts());
    assert_eq!(r.len(), 1);
    let mut u = qopts();
    u.union_default_graph = Some(true);
    let (_, r) = run("SELECT ?s ?o { ?s ?p ?o } ORDER BY ?o", u);
    assert_eq!(r, vec![vec![Some(iri("a")), Some(Literal::from(1).into())]]);
    let (e, _) = run("ASK { ?s ?p 2 }", qopts());
    assert!(e.boolean);
    assert_eq!(e.kind, FfiQueryKind::Ask);
    let (e, r) = run(
        "CONSTRUCT { ?s ?p ?o . GRAPH <http://ex.org/h> { ?s ?p ?o } } WHERE { GRAPH ?g { ?s ?p ?o } }",
        qopts(),
    );
    assert_eq!(e.kind, FfiQueryKind::Construct);
    assert_eq!(r.len(), 2);
    assert!(r.iter().any(|q| q[0].is_none()));
    // pre-bound variables
    let mut o = qopts();
    o.binding_names = vec!["s".into()];
    let mut v = Vec::new();
    write_term(&mut v, &iri("b"), &|_| None);
    o.binding_values = v;
    let (_, r) = run("SELECT ?o { ?s ?p ?o }", o);
    assert_eq!(r, vec![vec![Some(Literal::from(2).into())]]);
    // syntax errors
    let q = ds
        .prepare_query("SELECT * WHERE {".into(), qopts())
        .unwrap();
    assert_eq!(q.execute(1).unwrap_err().kind(), ErrorKind::SparqlSyntax);
    // cancellation from another thread
    let mut nt = String::new();
    for i in 0..3000 {
        nt.push_str(&format!(
            "<http://ex.org/x{i}> <http://ex.org/r> <http://ex.org/y{i}> .\n"
        ));
    }
    ds.load_bytes(nt.into_bytes(), "nt".into(), None, None)
        .unwrap();
    let q = ds
        .prepare_query(
            "SELECT (COUNT(*) AS ?n) { ?a <http://ex.org/r> ?b . ?c <http://ex.org/r> ?d . ?e <http://ex.org/r> ?f FILTER(STR(?b) < STR(?d) && STR(?d) < STR(?f)) }".into(),
            qopts(),
        )
        .unwrap();
    let q2 = q.clone();
    let t = std::thread::spawn(move || q2.execute(1).map(|_| ()));
    std::thread::sleep(std::time::Duration::from_millis(100));
    let start = std::time::Instant::now();
    q.cancel();
    let r = t.join().unwrap();
    assert_eq!(r.unwrap_err().kind(), ErrorKind::Cancelled);
    assert!(start.elapsed() < std::time::Duration::from_secs(2));
}

#[test]
fn persistent_dataset_is_locked_and_reopens() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db").to_string_lossy().into_owned();
    let file = dir.path().join("d #1.ttl");
    {
        let ds = FfiDataset::open(path.clone(), opts(BlankNodeMode::Dataset)).unwrap();
        ds.set_prefix("ex".into(), "http://ex.org/".into()).unwrap();
        std::fs::write(&file, "<#a> <http://ex.org/p> <http://ex.org/b> .").unwrap();
        let r = ds
            .load_files(
                vec![file.to_string_lossy().into_owned()],
                Some("http://ex.org/g".into()),
            )
            .unwrap();
        assert!(r.committed);
        assert_eq!(r.commit.quads, 1);
    }
    let ds = FfiDataset::open(path, opts(BlankNodeMode::Dataset)).unwrap();
    assert_eq!(
        ds.count(pattern(G::Named(&iri("g")), None, None, None))
            .unwrap(),
        1
    );
    let base = url::Url::from_file_path(file.canonicalize().unwrap()).unwrap();
    let subject = NamedNode::new(format!("{base}#a")).unwrap().into();
    assert_eq!(
        ds.count(pattern(G::Named(&iri("g")), Some(&subject), None, None))
            .unwrap(),
        1
    );
    assert_eq!(
        ds.prefixes().get("ex").map(String::as_str),
        Some("http://ex.org/")
    );
    assert!(ds.remove_prefix("ex".into()).unwrap());
    let caps = ds.capabilities();
    assert!(caps.functions.iter().any(|f| f.ends_with("#localname")));
    assert_eq!(ffi_version().encoding_version, encode::ENCODING_VERSION);
}

#[test]
fn named_snapshots_forks_history_and_streaming_dump() {
    let ds = FfiDataset::memory(opts(BlankNodeMode::Dataset));
    let w = ds.begin_write(None, true).unwrap().unwrap();
    let mut bytes = Vec::new();
    op(
        &mut bytes,
        true,
        None,
        &iri("s"),
        &iri("p"),
        &Literal::from(1).into(),
    );
    w.apply(bytes).unwrap();
    let first = w.commit().unwrap().commit.seq;
    ds.snapshots_create("before".into(), "head".into(), None, None, false)
        .unwrap();
    let w = ds.begin_write(None, true).unwrap().unwrap();
    let mut bytes = Vec::new();
    op(
        &mut bytes,
        true,
        None,
        &iri("s"),
        &iri("p"),
        &Literal::from(2).into(),
    );
    w.apply(bytes).unwrap();
    w.commit().unwrap();
    let historical = ds.begin_read_at("snapshot:before".into()).unwrap();
    assert_eq!(historical.commit_seq(), first);
    assert_eq!(
        historical
            .fork()
            .count(pattern(G::Any, None, None, None))
            .unwrap(),
        1
    );
    assert_eq!(ds.commits("latest".into(), None, 10).unwrap().len(), 3);
    let dump = historical
        .dump_cursor("application/n-quads".into())
        .unwrap();
    let control = FfiOperation::new(None);
    let mut output = Vec::new();
    loop {
        let b = dump.next_chunk(1, control.clone()).unwrap();
        output.extend(b.batch);
        if b.done {
            break;
        }
    }
    let output = String::from_utf8(output).unwrap();
    assert!(output.contains("1"));
    assert!(!output.contains("\"2\""));
    control.cancel();
    assert!(ds.compact(control).is_err());
}

#[test]
fn select_cursor_batches_restart_and_pin_the_prepared_snapshot() {
    let ds = FfiDataset::memory(opts(BlankNodeMode::Dataset));
    let data = (0..100)
        .map(|i| format!("<http://ex.org/s{i}> <http://ex.org/p> {i} .\n"))
        .collect::<String>();
    ds.load_bytes(data.into_bytes(), "text/turtle".into(), None, None)
        .unwrap();
    let query = ds
        .prepare_query("SELECT ?s ?o { ?s <http://ex.org/p> ?o }".into(), qopts())
        .unwrap();
    let cursor = query.open_cursor(2, 1 << 20, false).unwrap();
    assert_eq!(cursor.variables(), vec!["s", "o"]);
    assert_eq!(cursor.status().unwrap(), "open");
    let statistics: serde_json::Value =
        serde_json::from_str(&cursor.stats_json().unwrap()).unwrap();
    assert_eq!(statistics["stats"]["rowsProduced"], 0);
    assert!(serde_json::from_str::<serde_json::Value>(&cursor.plan_json().unwrap()).is_ok());
    ds.load_bytes(
        b"<http://ex.org/late> <http://ex.org/p> 101 .".to_vec(),
        "text/turtle".into(),
        None,
        None,
    )
    .unwrap();
    let mut dictionary = Vec::new();
    let mut got = Vec::new();
    loop {
        let batch = cursor.next_batch(3).unwrap();
        assert_ne!(batch.batch[1] & encode::FLAG_RESTART, 0);
        let decoded = rows(&batch.batch, &mut dictionary);
        assert!(decoded.len() <= 3);
        assert!(dictionary.len() <= 6);
        got.extend(decoded);
        if batch.done {
            break;
        }
    }
    assert_eq!(got.len(), 100);
    assert_eq!(cursor.status().unwrap(), "complete");
    cursor.release();
    assert_eq!(cursor.status().unwrap(), "complete");
    assert!(cursor.next_batch(3).unwrap().done);
}

#[test]
fn select_cursor_cancel_is_fused_and_transactions_reject_cursor_escape() {
    let ds = FfiDataset::memory(opts(BlankNodeMode::Dataset));
    let query = ds
        .prepare_query("SELECT ?x { VALUES ?x { 1 2 3 } }".into(), qopts())
        .unwrap();
    let cursor = query.open_cursor(1, 1 << 20, false).unwrap();
    assert!(!cursor.next_batch(1).unwrap().done);
    cursor.cancel();
    assert_eq!(
        cursor.next_batch(1).err().unwrap().kind(),
        ErrorKind::Cancelled
    );
    assert_eq!(cursor.status().unwrap(), "failed");
    assert!(cursor.next_batch(1).unwrap().done);
    let tx = ds.begin_write(None, true).unwrap().unwrap();
    let query = tx
        .prepare_query("SELECT ?x { VALUES ?x { 1 } }".into(), qopts())
        .unwrap();
    assert_eq!(
        query.open_cursor(1, 1 << 20, false).err().unwrap().kind(),
        ErrorKind::Invalid
    );
    assert!(query.execute(1).unwrap().done);
    tx.abort();
}

#[test]
fn select_cursor_pending_batch_is_open_until_delivered_or_closed() {
    let ds = FfiDataset::memory(opts(BlankNodeMode::Dataset));
    let q = ds
        .prepare_query("SELECT ?x { VALUES ?x { 1 2 3 } }".into(), qopts())
        .unwrap();
    let cursor = q.open_cursor(4096, 1 << 20, false).unwrap();
    assert!(!cursor.next_batch(1).unwrap().done);
    assert_eq!(cursor.status().unwrap(), "open");
    cursor.release();
    assert_eq!(cursor.status().unwrap(), "stopped");
    assert!(cursor.next_batch(1).unwrap().done);
}

#[test]
fn automatic_execution_streams_large_scans_with_the_rows_of_eager() {
    let ds = FfiDataset::memory(opts(BlankNodeMode::Dataset));
    let data = (0..5000)
        .map(|i| format!("<http://ex.org/s{i}> <http://ex.org/p> {} .\n", i % 7))
        .collect::<String>();
    ds.load_bytes(data.into_bytes(), "text/turtle".into(), None, None)
        .unwrap();
    let run = |q: &FfiQuery, auto: bool| {
        let e = q.execute_with(10, auto).unwrap();
        let streams = q.streams();
        let mut table = Vec::new();
        let mut out = rows(&e.batch, &mut table);
        let mut done = e.done;
        while !done {
            let b = q.next_batch(777).unwrap();
            out.extend(rows(&b.batch, &mut table));
            done = b.done;
        }
        assert!(!q.streams(), "the last batch frees the cursor");
        out.sort_by_key(|row| format!("{row:?}"));
        (e.payload.variables, out, streams)
    };
    let text = "SELECT ?s ?o { ?s <http://ex.org/p> ?o }";
    let (vars, eager, streamed) = run(&ds.prepare_query(text.into(), qopts()).unwrap(), false);
    assert!(!streamed);
    let (auto_vars, auto, streamed) = run(&ds.prepare_query(text.into(), qopts()).unwrap(), true);
    assert!(streamed, "a scan of 5000 rows streams");
    assert_eq!((auto_vars, auto.len()), (vars, 5000));
    assert_eq!(auto, eager);
    // automatic execution streams a small result too, with the rows of eager
    let small = "SELECT ?s { ?s <http://ex.org/p> 3 } LIMIT 20";
    let (_, small_eager, _) = run(&ds.prepare_query(small.into(), qopts()).unwrap(), false);
    let (_, small_auto, streamed) = run(&ds.prepare_query(small.into(), qopts()).unwrap(), true);
    assert!(streamed, "automatic execution streams every query");
    assert_eq!(small_auto.len(), 20);
    assert_eq!(small_auto, small_eager);
    let ask = ds
        .prepare_query("ASK { ?s <http://ex.org/p> 3 }".into(), qopts())
        .unwrap();
    assert!(ask.execute_with(10, true).unwrap().boolean);
    // a write transaction has no cursors, so automatic execution runs eagerly there
    let tx = ds.begin_write(None, true).unwrap().unwrap();
    let q = tx.prepare_query(text.into(), qopts()).unwrap();
    let e = q.execute_with(10, true).unwrap();
    assert!(!e.done && !q.streams());
    tx.abort();
    // cancelling a streamed query fails its next batch, after which the rows end
    let q = ds.prepare_query(text.into(), qopts()).unwrap();
    assert!(!q.execute_with(10, true).unwrap().done);
    q.cancel();
    assert_eq!(q.next_batch(10).err().unwrap().kind(), ErrorKind::Cancelled);
    assert!(q.next_batch(10).unwrap().done);
    // releasing a streamed query closes its cursor
    let q = ds.prepare_query(text.into(), qopts()).unwrap();
    assert!(!q.execute_with(10, true).unwrap().done);
    q.release();
    assert!(!q.streams());
    assert!(q.next_batch(10).unwrap().done);
}

/// Automatic CONSTRUCT and DESCRIBE stream their quads from a graph cursor, and the quads
/// read back are those of eager execution.
#[test]
fn automatic_construct_and_describe_stream_the_quads_of_eager() {
    let ds = FfiDataset::memory(opts(BlankNodeMode::Dataset));
    let data = (0..3000)
        .map(|i| format!("<http://ex.org/s{i}> <http://ex.org/p> {} .\n", i % 7))
        .collect::<String>();
    ds.load_bytes(data.into_bytes(), "text/turtle".into(), None, None)
        .unwrap();
    let run = |text: &str, auto: bool| {
        let q = ds.prepare_query(text.into(), qopts()).unwrap();
        let e = q.execute_with(10, auto).unwrap();
        let streams = q.streams();
        assert!(e.variables.is_empty());
        let mut table = Vec::new();
        let mut out = rows(&e.batch, &mut table);
        let mut done = e.done;
        while !done {
            let b = q.next_batch(333).unwrap();
            out.extend(rows(&b.batch, &mut table));
            done = b.done;
        }
        assert!(!q.streams(), "the last batch frees the cursor");
        out.sort_by_key(|row| format!("{row:?}"));
        (e.kind, out, streams)
    };
    let construct = "CONSTRUCT { ?s <http://ex.org/q> ?o . GRAPH <http://ex.org/g> { ?s <http://ex.org/r> ?o } } WHERE { ?s <http://ex.org/p> ?o }";
    let describe = "DESCRIBE ?s WHERE { ?s <http://ex.org/p> ?o }";
    for (text, kind, len) in [
        (construct, FfiQueryKind::Construct, 6000),
        (describe, FfiQueryKind::Describe, 3000),
    ] {
        let (eager_kind, eager, streamed) = run(text, false);
        assert!(!streamed);
        assert_eq!((eager_kind, eager.len()), (kind, len));
        let (auto_kind, auto, streamed) = run(text, true);
        assert!(streamed, "automatic {kind:?} streams its quads");
        assert_eq!(auto_kind, kind);
        assert_eq!(auto, eager);
        assert!(auto.iter().all(|q| q.len() == 4));
    }
    assert!(
        run(construct, true)
            .1
            .iter()
            .any(|q| q[0] == Some(iri("g")))
    );
    // a graph whose quads fit the first batch ends in the call, with its timing
    let q = ds
        .prepare_query(
            "CONSTRUCT { ?s <http://ex.org/q> 3 } WHERE { ?s <http://ex.org/p> 3 } LIMIT 5".into(),
            qopts(),
        )
        .unwrap();
    let e = q.execute_with(100, true).unwrap();
    assert!(e.done && !q.streams());
    let mut table = Vec::new();
    assert_eq!(rows(&e.batch, &mut table).len(), 5);
    assert!(e.timing.total_ms > 0.0);
    // cancelling a streamed graph fails its next batch, after which the quads end
    let q = ds.prepare_query(construct.into(), qopts()).unwrap();
    assert!(!q.execute_with(10, true).unwrap().done);
    q.cancel();
    assert_eq!(q.next_batch(10).err().unwrap().kind(), ErrorKind::Cancelled);
    assert!(q.next_batch(10).unwrap().done);
    // releasing a streamed graph closes its cursor
    let q = ds.prepare_query(describe.into(), qopts()).unwrap();
    assert!(!q.execute_with(10, true).unwrap().done);
    q.release();
    assert!(!q.streams());
    assert!(q.next_batch(10).unwrap().done);
}

/// Automatic execution runs a query with initial bindings eagerly, as the server does,
/// and its rows are those of eager execution.
#[test]
fn automatic_execution_streams_initial_bindings() {
    let ds = FfiDataset::memory(opts(BlankNodeMode::Dataset));
    let data = (0..700)
        .map(|i| format!("<http://ex.org/s{i}> <http://ex.org/p> {} .\n", i % 7))
        .collect::<String>();
    ds.load_bytes(data.into_bytes(), "text/turtle".into(), None, None)
        .unwrap();
    let bound = || {
        let mut o = qopts();
        o.binding_names = vec!["o".into()];
        write_term(&mut o.binding_values, &Literal::from(3).into(), &|_| None);
        o
    };
    for text in [
        "SELECT ?s ?o { ?s <http://ex.org/p> ?o }",
        "CONSTRUCT { ?s <http://ex.org/q> <http://ex.org/x> } WHERE { ?s <http://ex.org/p> ?o }",
    ] {
        let run = |auto: bool| {
            let q = ds.prepare_query(text.into(), bound()).unwrap();
            let e = q.execute_with(10, auto).unwrap();
            assert!(!e.done, "{text} with auto={auto}");
            assert_eq!(
                q.streams(),
                auto,
                "{text}: auto={auto} should match streaming cursor state"
            );
            let mut table = Vec::new();
            let mut out = rows(&e.batch, &mut table);
            let mut done = e.done;
            while !done {
                let b = q.next_batch(50).unwrap();
                out.extend(rows(&b.batch, &mut table));
                done = b.done;
            }
            out.sort_by_key(|row| format!("{row:?}"));
            out
        };
        let eager = run(false);
        assert_eq!(eager.len(), 100, "{text}");
        assert_eq!(run(true), eager);
    }
}

#[test]
fn automatic_execution_preserves_prepared_template_only_construct_bindings() {
    let ds = FfiDataset::memory(opts(BlankNodeMode::Dataset));
    let data = (0..25)
        .map(|i| format!("<http://ex.org/x{i}> <http://ex.org/p> {i} .\n"))
        .collect::<String>();
    ds.load_bytes(data.into_bytes(), "text/turtle".into(), None, None)
        .unwrap();
    let text = "CONSTRUCT { ?s <http://ex.org/q> ?o } WHERE { ?x <http://ex.org/p> ?o }";
    let plan = ds.prepare_plan(text.into(), qopts()).unwrap();
    let mut vals = Vec::new();
    write_term(
        &mut vals,
        &NamedNode::new("http://ex.org/boundSubject").unwrap().into(),
        &|_| None,
    );
    let run = |auto: bool| {
        let q = plan
            .bind(vec!["s".into()], vals.clone(), None, None)
            .unwrap();
        let e = q.execute_with(5, auto).unwrap();
        assert!(!e.done, "auto={auto}");
        assert_eq!(q.streams(), auto, "auto={auto}");
        let mut table = Vec::new();
        let mut out = rows(&e.batch, &mut table);
        let mut done = e.done;
        while !done {
            let b = q.next_batch(10).unwrap();
            out.extend(rows(&b.batch, &mut table));
            done = b.done;
        }
        out.sort_by_key(|row| format!("{row:?}"));
        out
    };
    let eager = run(false);
    assert_eq!(eager.len(), 25);
    assert_eq!(run(true), eager);
}

/// A SELECT that automatic execution streams reports the cursor's timing, which is the
/// whole query's when the first batch ends its rows.
#[test]
fn automatic_select_reports_the_cursor_timing() {
    let ds = FfiDataset::memory(opts(BlankNodeMode::Dataset));
    let data = (0..64)
        .map(|i| format!("<http://ex.org/s{i}> <http://ex.org/p> {i} .\n"))
        .collect::<String>();
    ds.load_bytes(data.into_bytes(), "text/turtle".into(), None, None)
        .unwrap();
    let text = "SELECT ?s ?o { ?s <http://ex.org/p> ?o } ORDER BY ?o";
    let q = ds.prepare_query(text.into(), qopts()).unwrap();
    let e = q.execute_with(100, true).unwrap();
    assert!(e.done && !q.streams());
    let t = &e.timing;
    assert!(t.total_ms > 0.0, "{t:?}");
    assert!(t.parse_ms + t.plan_ms + t.exec_ms > 0.0, "{t:?}");
    assert!(t.total_ms >= t.exec_ms, "{t:?}");
    // an open cursor reports the work of its first batch
    let q = ds.prepare_query(text.into(), qopts()).unwrap();
    let e = q.execute_with(10, true).unwrap();
    assert!(!e.done && q.streams());
    assert!(e.timing.total_ms > 0.0, "{:?}", e.timing);
}

#[test]
fn automatic_scan_streams_distinct_terms_under_two_mib() {
    const ROWS: usize = 150_000;
    // Match Jena's default term cache and its first and subsequent wire requests.
    let ds = FfiDataset::memory(DatasetOptions {
        term_cache_size: 262_144,
        ..opts(BlankNodeMode::Dataset)
    });
    let data = (0..ROWS)
        .map(|i| format!("<urn:s{i}> <urn:name> \"name {i}\" .\n"))
        .collect::<String>();
    ds.load_bytes(data.into_bytes(), "nt".into(), None, None)
        .unwrap();
    let prepare = || {
        let mut options = qopts();
        options.max_memory_bytes = Some(2 << 20);
        ds.prepare_query("SELECT ?s ?n { ?s <urn:name> ?n }".into(), options)
            .unwrap()
    };

    let query = prepare();
    let mut dictionary = Vec::new();
    let mut seen = vec![false; ROWS];
    let mut check = |batch: &[u8]| {
        for row in rows(batch, &mut dictionary) {
            let [Some(Term::NamedNode(subject)), Some(Term::Literal(name))] = row.as_slice() else {
                panic!("unexpected row {row:?}");
            };
            let i: usize = subject
                .as_str()
                .strip_prefix("urn:s")
                .unwrap()
                .parse()
                .unwrap();
            assert_eq!(name.value(), format!("name {i}"));
            assert!(!seen[i]);
            seen[i] = true;
        }
    };
    // Include the credit for UniFFI lowering, held through each delivery.
    {
        let delivery = FfiDelivery::new();
        let first = delivery.execute(query.clone(), 256, true).unwrap();
        assert!(query.streams());
        check(&first.batch);
    }
    loop {
        let delivery = FfiDelivery::new();
        let next = delivery.query_batch(query.clone(), 8192).unwrap();
        check(&next.batch);
        if next.done {
            break;
        }
    }
    assert!(seen.into_iter().all(|found| found));
    assert_eq!(ds.inner.term_budget.used(), 0);
    assert_eq!(
        prepare().execute_with(256, false).unwrap_err().kind(),
        ErrorKind::BudgetExceeded
    );
}

/// A streamed query's batches share one term dictionary up to the dataset's term cache
/// size. With more distinct terms than that, the dictionary restarts, and the rows read
/// back are still those of eager execution.
#[test]
fn automatic_batches_restart_a_full_shared_dictionary() {
    let ds = FfiDataset::memory(DatasetOptions {
        term_cache_size: 100,
        ..opts(BlankNodeMode::Dataset)
    });
    let data = (0..5000)
        .map(|i| format!("<http://ex.org/s{i}> <http://ex.org/p> \"v{i}\" .\n"))
        .collect::<String>();
    ds.load_bytes(data.into_bytes(), "text/turtle".into(), None, None)
        .unwrap();
    let text = "SELECT ?s ?o { ?s <http://ex.org/p> ?o }";
    let run = |auto: bool| {
        let q = ds.prepare_query(text.into(), qopts()).unwrap();
        let e = q.execute_with(10, auto).unwrap();
        assert_eq!(q.streams(), auto);
        let mut table = Vec::new();
        let mut out = rows(&e.batch, &mut table);
        let (mut done, mut restarts) = (e.done, 0);
        while !done {
            let b = q.next_batch(300).unwrap();
            restarts += usize::from(b.batch[1] & encode::FLAG_RESTART != 0);
            out.extend(rows(&b.batch, &mut table));
            done = b.done;
        }
        out.sort_by_key(|row| format!("{row:?}"));
        (out, restarts)
    };
    let (eager, _) = run(false);
    let (auto, restarts) = run(true);
    assert_eq!(auto.len(), 5000);
    assert_eq!(auto, eager);
    assert!(restarts > 0, "the dictionary restarted");
}

#[test]
fn prepared_bindings_validate_names_before_decoding_and_consume_the_batch() {
    let ds = FfiDataset::memory(opts(BlankNodeMode::Dataset));
    let plan = ds.prepare_plan("ASK { ?s ?p ?o }".into(), qopts()).unwrap();
    let failure = |names: &[&str], bytes| {
        plan.bind(
            names.iter().map(|s| s.to_string()).collect(),
            bytes,
            None,
            None,
        )
        .err()
        .unwrap()
    };
    // Neither an unknown nor a duplicate name should consume the missing value.
    assert_eq!(failure(&["unknown"], vec![]).kind(), ErrorKind::Invalid);
    assert_eq!(
        failure(&["?s", "$s"], vec![NONE]).to_string(),
        "Invalid: duplicate binding for '?s'"
    );
    assert_eq!(failure(&["s"], vec![]).kind(), ErrorKind::Malformed);
    assert_eq!(
        failure(&["s"], vec![DEFAULT_GRAPH]).kind(),
        ErrorKind::Invalid
    );
    assert_eq!(failure(&[], vec![NONE]).kind(), ErrorKind::Malformed);
    assert_eq!(
        failure(&["s"], vec![NONE, NONE]).kind(),
        ErrorKind::Malformed
    );

    let mut bytes = vec![NONE];
    write_term(&mut bytes, &iri("value"), &|_| None);
    bytes.extend([encode::REPEAT, 0]);
    plan.bind(
        vec!["p".into(), "?s".into(), "$o".into()],
        bytes,
        None,
        None,
    )
    .unwrap();
}

#[test]
fn prepared_plan_reuses_parse_validates_bindings_and_supports_all_forms() {
    let ds = FfiDataset::memory(opts(BlankNodeMode::Dataset));
    let data = concat!(
        "<http://ex.org/alice> <http://ex.org/name> \"Alice\" .\n",
        "<http://ex.org/bob> <http://ex.org/name> \"Bob\" .\n",
        "<http://ex.org/alice> <http://ex.org/knows> <http://ex.org/bob> .\n",
    );
    ds.load_bytes(data.as_bytes().to_vec(), "ntriples".into(), None, None)
        .unwrap();

    // Invalid SPARQL fails at prepare_plan time
    let bad = ds.prepare_plan("SELECT ?x WHERE { BROKEN".into(), qopts());
    assert_eq!(bad.err().unwrap().kind(), ErrorKind::SparqlSyntax);

    // SELECT with parameter binding skips parsing (parse_ms == 0.0)
    let plan = ds
        .prepare_plan(
            "SELECT ?name WHERE { ?person <http://ex.org/name> ?name }".into(),
            qopts(),
        )
        .unwrap();
    assert_eq!(plan.kind(), FfiQueryKind::Select);
    assert_eq!(plan.variables(), vec!["name"]);
    assert!(plan.parameters().contains(&"person".to_string()));

    let mut val = Vec::new();
    write_term(&mut val, &iri("alice"), &|_| None);
    let q1 = plan
        .bind(vec!["person".into()], val.clone(), None, None)
        .unwrap();
    let e1 = q1.execute(100).unwrap();
    assert_eq!(e1.timing.parse_ms, 0.0);
    let mut table = Vec::new();
    let r1 = rows(&e1.batch, &mut table);
    assert_eq!(r1.len(), 1);
    assert_eq!(
        r1[0][0],
        Some(Term::Literal(Literal::new_simple_literal("Alice")))
    );

    // Unknown variable binding is rejected
    let err = plan
        .bind(vec!["no_such_var".into()], val.clone(), None, None)
        .err()
        .unwrap();
    assert_eq!(err.kind(), ErrorKind::Invalid);

    // SELECT * preserves original variable order
    let star = ds
        .prepare_plan(
            "SELECT * WHERE { ?s <http://ex.org/name> ?name }".into(),
            qopts(),
        )
        .unwrap();
    assert_eq!(star.variables(), vec!["s", "name"]);

    // ASK & CONSTRUCT with template-bound variable
    let ask_plan = ds
        .prepare_plan("ASK { ?s <http://ex.org/knows> ?o }".into(), qopts())
        .unwrap();
    assert_eq!(ask_plan.kind(), FfiQueryKind::Ask);
    let mut ask_vals = Vec::new();
    write_term(&mut ask_vals, &iri("alice"), &|_| None);
    write_term(&mut ask_vals, &iri("bob"), &|_| None);
    let ask_q = ask_plan
        .bind(vec!["s".into(), "o".into()], ask_vals, None, None)
        .unwrap();
    assert!(ask_q.execute(10).unwrap().boolean);

    let con_plan = ds
        .prepare_plan(
            "CONSTRUCT { ?s <http://ex.org/label> ?name } WHERE { ?s <http://ex.org/name> ?name }"
                .into(),
            qopts(),
        )
        .unwrap();
    assert_eq!(con_plan.kind(), FfiQueryKind::Construct);
    let con_q = con_plan
        .bind(vec!["s".into()], val.clone(), None, None)
        .unwrap();
    let con_e = con_q.execute(100).unwrap();
    let mut ctable = Vec::new();
    let quads = rows(&con_e.batch, &mut ctable);
    assert_eq!(quads.len(), 1);
    assert_eq!(
        quads[0][3],
        Some(Term::Literal(Literal::new_simple_literal("Alice")))
    );

    // Read transaction snapshot isolation & cross-dataset rejection
    let rtx = ds.begin_read();
    ds.load_bytes(
        b"<http://ex.org/carol> <http://ex.org/name> \"Carol\" .\n".to_vec(),
        "ntriples".into(),
        None,
        None,
    )
    .unwrap();
    let mut carol_val = Vec::new();
    write_term(&mut carol_val, &iri("carol"), &|_| None);
    let old_q = plan
        .bind_read(rtx, vec!["person".into()], carol_val.clone(), None, None)
        .unwrap();
    let mut otable = Vec::new();
    assert!(rows(&old_q.execute(10).unwrap().batch, &mut otable).is_empty());
    let head_q = plan
        .bind(vec!["person".into()], carol_val, None, None)
        .unwrap();
    let mut htable = Vec::new();
    assert_eq!(
        rows(&head_q.execute(10).unwrap().batch, &mut htable).len(),
        1
    );

    let other = FfiDataset::memory(opts(BlankNodeMode::Dataset));
    let other_rtx = other.begin_read();
    assert_eq!(
        plan.bind_read(other_rtx, Vec::new(), Vec::new(), None, None)
            .err()
            .unwrap()
            .kind(),
        ErrorKind::Invalid
    );
}

#[test]
fn progress_listener_and_load_with_report_monotonic_progress_and_cancel() {
    struct SharedRecorder(Arc<std::sync::Mutex<Vec<(f32, String)>>>);
    impl FfiProgressListener for SharedRecorder {
        fn on_progress(&self, fraction: f32, message: String) {
            self.0.lock().unwrap().push((fraction, message));
        }
    }

    let ds = FfiDataset::memory(opts(BlankNodeMode::Dataset));
    let events = Arc::new(std::sync::Mutex::new(Vec::new()));

    let op = FfiOperation::with_listener(None, Box::new(SharedRecorder(events.clone())));
    let receipt = ds
        .load_bytes_with(
            b"<http://ex.org/a> <http://ex.org/p> \"1\" .\n".to_vec(),
            "ntriples".into(),
            None,
            None,
            op.clone(),
        )
        .unwrap();
    assert_eq!(receipt.commit.inserted, 1);
    let recorded = events.lock().unwrap().clone();
    assert!(recorded.len() >= 2);
    assert_eq!(recorded.first().unwrap().0, 0.0);
    assert_eq!(recorded.last().unwrap().0, 1.0);
    for pair in recorded.windows(2) {
        assert!(pair[0].0 <= pair[1].0, "progress must be monotonic");
    }

    // Pre-cancelled operation refuses load_bytes_with
    let cancelled = FfiOperation::new(None);
    cancelled.cancel();
    let err = ds
        .load_bytes_with(
            b"<http://ex.org/b> <http://ex.org/p> \"2\" .\n".to_vec(),
            "ntriples".into(),
            None,
            None,
            cancelled,
        )
        .err()
        .unwrap();
    assert_eq!(err.kind(), ErrorKind::Cancelled);
}

#[test]
fn dataset_metrics_reports_store_and_cache_counters() {
    let dir = tempfile::tempdir().unwrap();
    let ds = FfiDataset::open(
        dir.path().to_str().unwrap().into(),
        opts(BlankNodeMode::Dataset),
    )
    .unwrap();
    let m0 = ds.metrics(false);
    assert_eq!(m0.quads, 0);
    assert_eq!(m0.disk_bytes, 0);
    ds.load_bytes(
        b"<http://ex.org/a> <http://ex.org/p> \"1\" .\n<http://ex.org/b> <http://ex.org/p> \"2\" .\n".to_vec(),
        "ntriples".into(),
        None,
        None,
    )
    .unwrap();
    let m_fast = ds.metrics(false);
    assert_eq!(m_fast.quads, 2);
    assert!(m_fast.commit >= 1);
    assert_eq!(m_fast.disk_bytes, 0);

    // Finish the queued change-log write before comparing two directory walks.
    ds.inner.ds.store().flush_change_log().unwrap();
    let m_full = ds.metrics(true);
    assert_eq!(m_full.quads, 2);
    assert!(m_full.disk_bytes > 0);
    assert_eq!(ds.disk_bytes(), m_full.disk_bytes);
}

#[test]
fn prepared_plan_unicode_keywords_subquery_and_weak_dataset_release() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().to_str().unwrap().to_owned();
    let ds = FfiDataset::open(path.clone(), opts(BlankNodeMode::Dataset)).unwrap();
    ds.load_bytes(
        b"<http://ex.org/alice> <http://ex.org/name> \"Alice\" .\n<http://ex.org/bob> <http://ex.org/name> \"Bob\" .\n".to_vec(),
        "ntriples".into(),
        None,
        None,
    )
    .unwrap();

    // Multi-byte Unicode variable name must not panic
    let uni = ds
        .prepare_plan(
            "SELECT ?\u{00e9} WHERE { ?s <http://ex.org/name> ?\u{00e9} }".into(),
            qopts(),
        )
        .unwrap();
    assert_eq!(uni.kind(), FfiQueryKind::Select);
    assert_eq!(uni.variables(), vec!["\u{00e9}".to_owned()]);
    assert!(uni.parameters().contains(&"\u{00e9}".to_owned()));

    // Variables named ?where and ?from must be extracted cleanly
    let kw = ds
        .prepare_plan(
            "SELECT ?where ?from WHERE { ?where <http://ex.org/name> ?from }".into(),
            qopts(),
        )
        .unwrap();
    assert_eq!(kw.variables(), vec!["where".to_owned(), "from".to_owned()]);

    // SELECT * over a subquery exposes only outer visible variables, not inner locals
    let sub = ds
        .prepare_plan(
            "SELECT * WHERE { { SELECT ?outer WHERE { ?inner <http://ex.org/name> ?outer } } }"
                .into(),
            qopts(),
        )
        .unwrap();
    assert_eq!(sub.variables(), vec!["outer".to_owned()]);

    // Parameters used only inside < and <= comparisons must not be swallowed as IRIs
    for cmp in ["<", "<="] {
        let q =
            format!("SELECT ?s WHERE {{ ?s <http://ex.org/score> ?v FILTER(?v {cmp} ?ceiling) }}");
        let plan = ds.prepare_plan(q, qopts()).unwrap();
        assert_eq!(plan.kind(), FfiQueryKind::Select);
        assert_eq!(plan.variables(), vec!["s".to_owned()]);
        assert!(
            plan.parameters().contains(&"ceiling".to_owned()),
            "missing ?ceiling for operator {cmp}: {:?}",
            plan.parameters()
        );
    }

    // Valid IRIs containing Unicode whitespace (U+00A0) stay opaque through `>`
    let nbsp_ask = ds
        .prepare_plan(
            "BASE <http://example.org/a\u{00a0}b/> ASK { ?s <p> ?v }".into(),
            qopts(),
        )
        .unwrap();
    assert_eq!(nbsp_ask.kind(), FfiQueryKind::Ask);
    assert!(nbsp_ask.variables().is_empty());

    let nbsp_sel = ds
        .prepare_plan(
            "SELECT ?s WHERE { ?s <http://example.org/p\u{00a0}?ghost)> ?v }".into(),
            qopts(),
        )
        .unwrap();
    assert_eq!(nbsp_sel.kind(), FfiQueryKind::Select);
    assert_eq!(nbsp_sel.variables(), vec!["s".to_owned()]);
    assert!(!nbsp_sel.parameters().contains(&"ghost".to_owned()));

    // Holding an unclosed FfiPlan must NOT pin the persistent store lock once FfiDataset drops
    drop(ds);
    assert_eq!(
        uni.bind(Vec::new(), Vec::new(), None, None)
            .err()
            .unwrap()
            .kind(),
        ErrorKind::Invalid
    );
    let reopened = FfiDataset::open(path, opts(BlankNodeMode::Dataset)).unwrap();
    assert_eq!(reopened.metrics(false).quads, 2);
}

#[test]
fn operation_check_reports_cancel_and_timeout() {
    let op = FfiOperation::new(None);
    assert!(op.check().is_ok());
    op.cancel();
    assert_eq!(op.check().unwrap_err().kind(), ErrorKind::Cancelled);

    let timed = FfiOperation::new(Some(1));
    std::thread::sleep(std::time::Duration::from_millis(10));
    assert_eq!(timed.check().unwrap_err().kind(), ErrorKind::Timeout);
}

#[test]
fn native_nanos_measures_query_and_cursor_execution() {
    let dir = tempfile::tempdir().unwrap();
    let ds = FfiDataset::open(
        dir.path().to_str().unwrap().into(),
        opts(BlankNodeMode::Dataset),
    )
    .unwrap();
    let mut nt = String::new();
    for i in 0..32 {
        nt.push_str(&format!(
            "<http://ex.org/s{i}> <http://ex.org/p> \"{i}\" .\n"
        ));
    }
    ds.load_bytes(nt.into_bytes(), "ntriples".into(), None, None)
        .unwrap();

    // Additive timed auto execution returns native_nanos on TimedExecution and clears the accumulator
    let q = ds
        .prepare_query(
            "SELECT ?s ?o WHERE { ?s <http://ex.org/p> ?o }".into(),
            qopts(),
        )
        .unwrap();
    let te = q.execute_with_timed(4, true).unwrap();
    assert!(te.native_nanos > 0);
    assert_eq!(q.take_native_nanos(), 0);
    assert!(!te.execution.done);
    let b = q.next_batch(4).unwrap();
    assert!(!b.batch.is_empty());
    assert!(q.take_native_nanos() > 0);
    assert_eq!(q.take_native_nanos(), 0);

    // Additive timed eager execution also populates TimedExecution.native_nanos
    let eq = ds
        .prepare_query(
            "SELECT ?s WHERE { ?s <http://ex.org/p> ?o }".into(),
            qopts(),
        )
        .unwrap();
    let ete = eq.execute_timed(100).unwrap();
    assert!(ete.native_nanos > 0);
    assert!(ete.execution.done);
    assert_eq!(eq.take_native_nanos(), 0);

    // Legacy execute_with preserves Execution unchanged while accumulating native_nanos
    let legacy = ds
        .prepare_query(
            "SELECT ?s WHERE { ?s <http://ex.org/p> ?o }".into(),
            qopts(),
        )
        .unwrap();
    let le = legacy.execute_with(100, true).unwrap();
    assert!(le.done);
    assert!(legacy.take_native_nanos() > 0);
    assert_eq!(legacy.take_native_nanos(), 0);

    // Failed execution (already executed / cancelled) still accumulates native_nanos on FfiQuery
    let cancelled = ds
        .prepare_query(
            "SELECT ?s WHERE { ?s <http://ex.org/p> ?o }".into(),
            qopts(),
        )
        .unwrap();
    cancelled.cancel();
    assert!(cancelled.execute(10).is_err());
    assert!(cancelled.take_native_nanos() > 0);
    assert_eq!(cancelled.take_native_nanos(), 0);

    // Explicit cursor records open_cursor on FfiQuery and next_batch on FfiSelectCursor
    let cq = ds
        .prepare_query(
            "SELECT ?s ?o WHERE { ?s <http://ex.org/p> ?o }".into(),
            qopts(),
        )
        .unwrap();
    let cursor = cq.open_cursor(8, 1 << 20, true).unwrap();
    assert!(cq.take_native_nanos() > 0);
    assert_eq!(cq.take_native_nanos(), 0);
    let _ = cursor.next_batch(4).unwrap();
    assert!(cursor.take_native_nanos() > 0);
    assert_eq!(cursor.take_native_nanos(), 0);
}

/// Writes the operations of a write batch as the Kotlin `TermWriter` does: a term written
/// in full before at the top level of the batch is sent as a repeat of its position.
#[derive(Default)]
struct RepeatWriter {
    buf: Vec<u8>,
    seen: std::collections::HashMap<Term, usize>,
}

impl RepeatWriter {
    fn term(&mut self, t: &Term) {
        if let Some(&i) = self.seen.get(t) {
            self.buf.push(encode::REPEAT);
            let mut n = i as u64;
            loop {
                let b = (n & 0x7f) as u8;
                n >>= 7;
                if n == 0 {
                    self.buf.push(b);
                    break;
                }
                self.buf.push(b | 0x80);
            }
            return;
        }
        write_term(&mut self.buf, t, &|_| None);
        let next = self.seen.len();
        self.seen.insert(t.clone(), next);
    }

    fn op(&mut self, add: bool, g: Option<&Term>, s: &Term, p: &Term, o: &Term) {
        self.buf.push(if add { OP_ADD } else { OP_DELETE });
        match g {
            None => self.buf.push(DEFAULT_GRAPH),
            Some(g) => self.term(g),
        }
        for t in [s, p, o] {
            self.term(t);
        }
    }
}

type Op = (bool, Option<Term>, Term, Term, Term);

/// Apply the operations as one batch, written in full or with repeats.
fn apply_ops_batch(w: &FfiWriteTxn, ops: &[Op], repeats: bool) -> ApplyStats {
    let bytes = if repeats {
        let mut rw = RepeatWriter::default();
        for (add, g, s, p, o) in ops {
            rw.op(*add, g.as_ref(), s, p, o);
        }
        rw.buf
    } else {
        let mut b = Vec::new();
        for (add, g, s, p, o) in ops {
            op(&mut b, *add, g.as_ref(), s, p, o);
        }
        b
    };
    w.apply(bytes).unwrap()
}

/// Every quad of the dataset, with each blank node renamed by the order it first appears
/// in, so that two datasets that made their nodes in the same order compare equal.
fn canonical_quads(ds: &FfiDataset) -> Vec<Vec<Option<Term>>> {
    let mut all = find_all(ds, &pattern(G::Any, None, None, None));
    all.sort_by_key(|q| format!("{q:?}"));
    let mut names: std::collections::HashMap<String, String> = Default::default();
    fn rename(t: &Term, names: &mut std::collections::HashMap<String, String>) -> Term {
        match t {
            Term::BlankNode(b) => {
                let n = names.len();
                let name = names
                    .entry(b.as_str().to_string())
                    .or_insert_with(|| format!("n{n}"))
                    .clone();
                bnode(&name)
            }
            Term::Triple(tr) => {
                let s = match rename(&tr.subject.clone().into(), names) {
                    Term::NamedNode(n) => NamedOrBlankNode::NamedNode(n),
                    Term::BlankNode(b) => NamedOrBlankNode::BlankNode(b),
                    _ => unreachable!(),
                };
                oxrdf::Triple::new(s, tr.predicate.clone(), rename(&tr.object, names)).into()
            }
            t => t.clone(),
        }
    }
    for q in &mut all {
        for v in q.iter_mut().flatten() {
            *v = rename(v, &mut names);
        }
    }
    all
}

/// A batch whose terms repeat (tag 11) writes the same quads as the batch with every term
/// in full: each term is interned once, a blank node label names one node throughout the
/// batch, in a graph name and inside a triple term too, and a removal finds what an
/// earlier insert of the batch made.
#[test]
fn apply_with_repeats_writes_what_apply_in_full_writes() {
    let x = bnode("x");
    let y = bnode("y");
    let lit = |v: &str| -> Term { Literal::new_simple_literal(v).into() };
    let n = |i: i64| -> Term { Literal::from(i).into() };
    let tt: Term = oxrdf::Triple::new(
        BlankNode::new_unchecked("x"),
        NamedNode::new_unchecked("http://ex.org/says"),
        lit("hi"),
    )
    .into();
    let g = iri("g");
    let mut ops: Vec<Op> = Vec::new();
    for i in 0..40 {
        ops.push((true, None, iri(&format!("s{}", i % 7)), iri("p"), n(i % 5)));
        ops.push((
            true,
            Some(g.clone()),
            x.clone(),
            iri("q"),
            lit(&format!("v{}", i % 3)),
        ));
    }
    ops.push((true, None, y.clone(), iri("knows"), x.clone()));
    ops.push((true, Some(x.clone()), iri("s0"), iri("p"), tt.clone()));
    // removals of what the batch inserted, of a quad never written, and of a pattern
    // whose subject is a literal, which is skipped
    ops.push((false, None, iri("s1"), iri("p"), n(1)));
    ops.push((false, Some(g.clone()), x.clone(), iri("q"), lit("v0")));
    ops.push((false, None, iri("nobody"), iri("p"), n(1)));
    ops.push((false, None, bnode("never"), iri("p"), n(1)));
    ops.push((false, None, lit("not a subject"), iri("p"), n(1)));
    // and an insert again of a quad removed earlier in the batch
    ops.push((true, None, iri("s1"), iri("p"), n(1)));

    let mut results = Vec::new();
    for repeats in [false, true] {
        let ds = FfiDataset::memory(opts(BlankNodeMode::Dataset));
        let w = ds.begin_write(None, true).unwrap().unwrap();
        let st = apply_ops_batch(&w, &ops, repeats);
        w.commit().unwrap();
        results.push((
            st.inserted,
            st.deleted,
            canonical_quads(&ds),
            ds.label_count(),
        ));
    }
    assert_eq!(results[0], results[1]);
    let (inserted, deleted, quads, labels) = &results[0];
    // 7 × 5 distinct (s, p, o) give 35 candidates, of which i ↦ (i % 7, i % 5) hits 35
    // over 40 steps; three x-quads; y knows x; the quad in graph x
    assert_eq!(*inserted, 35 + 3 + 1 + 1 + 1);
    assert_eq!(*deleted, 2);
    assert_eq!(quads.len(), 35 + 2 + 1 + 1);
    // x and y are the two labels the dataset keeps
    assert_eq!(*labels, 2);
    // x is one node: the subject in graph g, the object of y, the graph name of the
    // triple-term quad and the subject inside the triple term
    let xs: std::collections::HashSet<_> = quads
        .iter()
        .flat_map(|q| {
            let mut v = Vec::new();
            if q[2] == Some(iri("q")) {
                v.push(q[1].clone());
            }
            if q[2] == Some(iri("knows")) {
                v.push(q[3].clone());
            }
            if let Some(Term::Triple(t)) = &q[3] {
                v.push(q[0].clone());
                v.push(Some(Term::from(t.subject.clone())));
            }
            v
        })
        .collect();
    assert_eq!(xs.len(), 1, "{xs:?}");
}

/// The blank nodes of a quad are linked before any of its terms is interned, as
/// `insert_linked` links a quad's: a `b…` label that names no stored node when the quad
/// arrives is a new node of its own, even when interning an earlier term of the same quad
/// makes the node that the label would name.
#[test]
fn apply_links_a_quads_labels_before_interning_its_terms() {
    let ds = FfiDataset::memory(opts(BlankNodeMode::Transaction));
    let w = ds.begin_write(None, false).unwrap().unwrap();
    let mut b = Vec::new();
    op(&mut b, true, None, &bnode("a"), &iri("p"), &iri("o"));
    w.apply(b).unwrap();
    w.commit().unwrap();
    let stored = find_all(&ds, &pattern(G::Any, None, Some(&iri("p")), None));
    let Some(Term::BlankNode(a)) = &stored[0][1] else {
        panic!("{stored:?}")
    };
    let a_id = sparkles::store::parse_bnode_label(a.as_str()).unwrap();
    // the label of the node the next fresh blank node becomes
    let next = sparkles::id::bnode_label(a_id.payload() + 1);

    for repeats in [false, true] {
        let w = ds.begin_write(None, false).unwrap().unwrap();
        let ops: Vec<Op> = vec![
            // a stored node's label is that node
            (true, None, Term::from(a.clone()), iri("r"), iri("o2")),
            (true, None, bnode("fresh"), iri("link"), bnode(&next)),
            (true, None, bnode("fresh"), iri("link2"), bnode(&next)),
        ];
        let st = apply_ops_batch(&w, &ops, repeats);
        assert_eq!(st.inserted, 3);
        let r = rows(
            &w.find(pattern(G::Any, None, Some(&iri("r")), None), 10)
                .unwrap()
                .batch,
            &mut Vec::new(),
        );
        assert_eq!(r[0][1], Some(Term::from(a.clone())));
        let links = rows(
            &w.find(pattern(G::Any, None, None, None), 100)
                .unwrap()
                .batch,
            &mut Vec::new(),
        );
        let link = links
            .iter()
            .find(|q| q[2] == Some(iri("link")))
            .unwrap()
            .clone();
        let link2 = links
            .iter()
            .find(|q| q[2] == Some(iri("link2")))
            .unwrap()
            .clone();
        // the subject and the object are two nodes, and each label keeps its node
        assert_ne!(link[1], link[3], "{link:?}");
        assert_eq!(link[1], link2[1]);
        assert_eq!(link[3], link2[3]);
        w.abort();
    }
}

/// A CONSTRUCT result read in small batches, whose term table restarts, gives the quads
/// that one batch gives.
#[test]
fn construct_batches_read_the_result_in_place() {
    let mut nt = String::new();
    for i in 0..50 {
        nt.push_str(&format!(
            "<http://ex.org/s{}> <http://ex.org/p> \"v{}\" <http://ex.org/g{}> .\n",
            i % 9,
            i % 4,
            i % 2
        ));
    }
    let text = "CONSTRUCT { ?s ?p ?o . GRAPH ?g { ?s <http://ex.org/in> ?g } } WHERE { GRAPH ?g { ?s ?p ?o } }";
    // a small term cache restarts the table between batches
    let read = |first: u32, later: u32, cache: u32| {
        let mut o = opts(BlankNodeMode::Dataset);
        o.term_cache_size = cache;
        let ds = FfiDataset::memory(o);
        ds.load_bytes(nt.clone().into_bytes(), "nq".into(), None, None)
            .unwrap();
        let q = ds.prepare_query(text.into(), qopts()).unwrap();
        let e = q.execute(first).unwrap();
        let mut table = Vec::new();
        let mut out = rows(&e.batch, &mut table);
        let mut done = e.done;
        let mut batches = 1;
        while !done {
            let b = q.next_batch(later).unwrap();
            out.extend(rows(&b.batch, &mut table));
            done = b.done;
            batches += 1;
        }
        out.sort_by_key(|q| format!("{q:?}"));
        (out, batches)
    };
    let (all, one) = read(10_000, 10_000, 1000);
    assert_eq!(one, 1);
    assert!(all.iter().any(|q| q[0].is_none()));
    assert!(all.iter().any(|q| q[0] == Some(iri("g1"))));
    let (small, many) = read(3, 4, 5);
    assert!(many > 3);
    assert_eq!(small, all);
}

mod boundaries {
    use super::*;
    use crate::encode::{FLAG_RESTART, IRI};
    fn dataset() -> Arc<FfiDataset> {
        FfiDataset::memory(DatasetOptions {
            blank_node_labels: BlankNodeMode::Transaction,
            read_only: false,
            term_cache_size: 1,
        })
    }

    fn add(ds: &FfiDataset, name: &str) {
        let data = format!("<urn:{name}> <urn:p> <urn:o> .");
        let r = ds
            .load_bytes(data.into_bytes(), "nt".into(), None, None)
            .unwrap();
        assert!(r.committed);
        assert_eq!(r.commit.inserted, 1);
    }

    fn encoded_iri(text: &str) -> Vec<u8> {
        assert!(text.len() < 128);
        let mut term = vec![IRI, text.len() as u8];
        term.extend_from_slice(text.as_bytes());
        term
    }

    #[test]
    fn parsed_projection_and_rebinding_use_the_requested_read() {
        let ds = dataset();
        add(&ds, "first");
        let read = ds.begin_read();
        let plan = ds
            .prepare_plan(
                "# ?ghost\nSELECT ?absent ?o WHERE { ?s <urn:p> ?o }".into(),
                qopts(),
            )
            .unwrap();
        assert_eq!(plan.variables(), ["absent", "o"]);
        assert!(!plan.parameters().iter().any(|p| p == "ghost"));
        add(&ds, "second");
        let names = vec!["s".to_string()];
        let pinned = plan
            .bind_read(read, names.clone(), encoded_iri("urn:second"), None, None)
            .unwrap();
        let empty = pinned.execute(1).unwrap();
        assert!(empty.done);
        assert_eq!(empty.variables, plan.variables());
        for name in ["urn:first", "urn:second", "urn:first"] {
            let q = plan
                .bind(names.clone(), encoded_iri(name), None, None)
                .unwrap();
            let rows = q.execute(1).unwrap();
            assert_eq!(rows.variables, plan.variables());
            assert!(rows.batch.windows(5).any(|w| w == b"urn:o"));
            assert_eq!(
                &rows.batch[rows.batch.len() - 8..rows.batch.len() - 4],
                &[0; 4]
            );
            assert!(empty.batch.len() < rows.batch.len());
        }
    }

    #[test]
    fn find_splits_large_terms_without_truncating_the_explicit_graph_copy() {
        let ds = dataset();
        let literal = "a".repeat(encode::MAX_BATCH_BYTES / 2);
        let input: String = (0..5)
            .map(|i| format!("<urn:s{i}> <urn:p> \"{literal}{i}\" .\n"))
            .collect();
        ds.load_bytes(input.into_bytes(), "nt".into(), None, None)
            .unwrap();
        let pattern = pattern(G::Any, None, None, None);
        let first = ds.find(pattern.clone(), 64).unwrap();
        let mut dictionary = Vec::new();
        let mut actual = rows(&first.batch, &mut dictionary);
        assert_eq!(actual.len(), 2);
        let cursor = first.cursor.unwrap();
        let next = cursor.next_batch(64).unwrap();
        assert!(!next.done);
        actual.extend(rows(&next.batch, &mut dictionary));
        assert_eq!(actual.len(), 4);
        let last = cursor.next_batch(64).unwrap();
        assert!(last.done);
        actual.extend(rows(&last.batch, &mut dictionary));
        assert_eq!(actual.len(), 5);
        assert_eq!(
            actual,
            rows(&ds.find_all(pattern).unwrap(), &mut Vec::new())
        );
    }

    #[test]
    fn batch_probes_remain_pinned_in_caller_order() {
        let ds = dataset();
        add(&ds, "first");
        let read = ds.begin_read();
        add(&ds, "second");
        let mut patterns = Vec::new();
        for name in ["urn:second", "urn:first", "urn:second"] {
            patterns.push(DEFAULT_GRAPH);
            patterns.extend(encoded_iri(name));
            patterns.extend([NONE, NONE]);
        }
        assert_eq!(read.contains_all(patterns.clone()).unwrap(), [0, 1, 0]);
        assert_eq!(ds.contains_all(patterns).unwrap(), [1, 1, 1]);
    }

    #[test]
    fn restart_and_release_do_not_poison_the_next_graph_execution() {
        let ds = dataset();
        for s in ["a", "b", "c"] {
            add(&ds, s);
        }
        let plan = ds
            .prepare_plan("CONSTRUCT { ?s ?p ?o } WHERE { ?s ?p ?o }".into(), qopts())
            .unwrap();
        for _ in 0..2 {
            let q = plan.bind(vec![], vec![], None, None).unwrap();
            assert!(!q.execute(1).unwrap().done);
            let next = q.next_batch(1).unwrap();
            assert_ne!(next.batch[1] & FLAG_RESTART, 0);
            assert!(!next.done);
            q.release();
            assert!(q.next_batch(1).unwrap().done);
        }
    }

    #[test]
    fn cancelled_operations_leave_the_writer_and_plan_reusable() {
        let ds = dataset();
        let op = FfiOperation::new(None);
        op.cancel();
        assert!(
            ds.load_bytes_with(
                b"<urn:a> <urn:p> <urn:o> .".to_vec(),
                "nt".into(),
                None,
                None,
                op
            )
            .is_err()
        );
        assert_eq!(ds.head_commit().quads, 0);
        let plan = ds.prepare_plan("ASK { ?s ?p ?o }".into(), qopts()).unwrap();
        let q = plan.bind(vec![], vec![], None, None).unwrap();
        q.cancel();
        assert!(q.execute(1).is_err());
        add(&ds, "ok");
        assert!(
            plan.bind(vec![], vec![], None, None)
                .unwrap()
                .execute(1)
                .unwrap()
                .boolean
        );
    }

    #[test]
    fn automatic_cursor_completion_still_allows_the_final_bridge_copy() {
        let ds = dataset();
        add(&ds, "one");
        add(&ds, "two");
        let query = || {
            ds.prepare_query("SELECT ?s { ?s ?p ?o }".into(), qopts())
                .unwrap()
        };
        let mut timed = query().execute_with_timed(8, true).unwrap();
        assert!(timed.execution.done);
        timed.cover_copy(timed.execution.variable_bytes()).unwrap();
        let q = query();
        let first = FfiDelivery::new()
            .execute_timed(q.clone(), 1, true)
            .unwrap();
        assert!(!first.execution.done && q.streams());
        let last = FfiDelivery::new().query_batch(q.clone(), 8).unwrap();
        assert!(last.done && !q.streams());
    }

    #[test]
    fn empty_streamed_select_charges_and_refuses_delivery_credit_in_both_bridges() {
        let ds = dataset();
        let wide_var = format!("v_{}", "x".repeat(48 << 10));
        let sparql = format!("SELECT ?{wide_var} WHERE {{ ?s ?p ?o }} LIMIT 0");

        // Credit path (cursor): empty streamed cursor retains and returns delivery credit.
        let q = ds.prepare_query(sparql.clone(), qopts()).unwrap();
        let c = q.open_cursor(8, 1 << 20, true).unwrap();
        let meter = c.memory_meter();
        let delivery = FfiDelivery::new();
        let batch = delivery.cursor_batch(c.clone(), 8).unwrap();
        assert!(batch.done);
        let payload = batch.batch.capacity() as u64;
        let wire = batch.batch.len() as u64 + 5;
        let charged = meter.live_bytes();
        assert!(charged >= payload + 3 * wire);
        drop(batch);
        drop(delivery);
        assert_eq!(meter.live_bytes() + payload + 3 * wire, charged);

        // Credit & refusal path (JNI): empty streamed execute_with_timed carries credit and
        // charges variable_bytes, refusing when the remaining query budget is exhausted.
        let mut tight = qopts();
        tight.max_memory_bytes = Some(160 << 10);
        let q_jni = ds.prepare_query(sparql.clone(), tight).unwrap();
        let mut timed = q_jni.execute_with_timed(8, true).unwrap();
        assert!(timed.execution.done);
        let before = timed
            .credit
            .as_ref()
            .expect("empty streamed SELECT must hold credit")
            .bytes();
        let var_bytes = timed.execution.variable_bytes();
        timed.cover_copy(var_bytes).unwrap();
        assert_eq!(
            timed.credit.as_ref().unwrap().bytes(),
            before + var_bytes as u64
        );
        let err = timed.cover_copy(160 << 10).unwrap_err();
        assert_eq!(FfiError::from(err).kind(), ErrorKind::BudgetExceeded);

        // Refusal path (UniFFI): many short projected variables make 3 * wire_bytes exceed
        // the parse peak, so execute_with_timed succeeds while FfiDelivery::execute_timed refuses.
        let many_vars = (0..4000)
            .map(|i| format!("?v{i}"))
            .collect::<Vec<_>>()
            .join(" ");
        let many_sparql = format!("SELECT {many_vars} WHERE {{ ?s ?p ?o }} LIMIT 0");
        let mut opts_uniffi = qopts();
        opts_uniffi.max_memory_bytes = Some(90 << 10);
        let q_uniffi = ds.prepare_query(many_sparql, opts_uniffi).unwrap();
        let err = FfiDelivery::new()
            .execute_timed(q_uniffi.clone(), 8, true)
            .unwrap_err();
        assert_eq!(err.kind(), ErrorKind::BudgetExceeded);
        assert!(!q_uniffi.streams());
    }

    #[test]
    fn uniffi_delivery_returns_credit_after_lowering_or_disposal() {
        use uniffi::Lower;
        let ds = oversized_select_dataset();
        for lower in [true, false] {
            let q = ds
                .prepare_query("SELECT ?o { ?s ?p ?o }".into(), qopts())
                .unwrap();
            let c = q.open_cursor(8, 1 << 20, true).unwrap();
            let meter = c.memory_meter();
            let delivery = FfiDelivery::new();
            let result = delivery.cursor_batch(c.clone(), 8).unwrap();
            assert!(result.batch.len() > 2 << 20);
            let payload = result.batch.capacity() as u64;
            let wire = result.batch.len() as u64 + 5;
            let before = meter.live_bytes();
            if lower {
                let buf = <Batch as Lower<UniFfiTag>>::lower(result);
                assert_eq!(meter.live_bytes(), before);
                let bytes = buf.destroy_into_vec();
                assert_eq!(bytes.len() as u64, wire);
                drop(bytes);
            } else {
                drop(result);
            }
            assert_eq!(meter.live_bytes(), before);
            drop(delivery);
            assert_eq!(meter.live_bytes() + payload + 3 * wire, before);
        }
    }

    #[test]
    fn graph_delivery_keeps_payload_credit_after_query_release() {
        let ds = dataset();
        for text in [
            "CONSTRUCT { <urn:s> <urn:p> 1 } WHERE {}",
            "CONSTRUCT { GRAPH <urn:g> { <urn:s> <urn:p> 1 } } WHERE {}",
        ] {
            for auto in [false, true] {
                let query = ds.prepare_query(text.into(), qopts()).unwrap();
                let mut result = query.execute_with(8, auto).unwrap();
                query.release();
                let bytes = result.batch.capacity() as u64;
                assert!(bytes > 12);
                assert_eq!(result.credit.as_ref().unwrap().bytes(), bytes);
                result.cover_copy(512).unwrap();
                assert_eq!(result.credit.as_ref().unwrap().bytes(), bytes + 512);
            }
        }
    }

    #[test]
    fn graph_dictionary_and_delivery_release_independently() {
        let ds = dataset();
        let result =
            sparkles::sparql::query(ds.head(), "SELECT * WHERE {}", &Default::default()).unwrap();
        let before = result.live_memory_bytes();
        let mut table = encode::TermTable::new(64);
        let mut writer = encode::GraphWriter::new(&mut table, 4);
        writer.admit(result.output_budget()).unwrap();
        let term = iri("graph");
        for i in 0..32 {
            let object = Term::Literal(Literal::from(i as i64));
            writer
                .row(
                    [
                        None,
                        Some(term.as_ref()),
                        Some(term.as_ref()),
                        Some(object.as_ref()),
                    ],
                    &|_| None,
                )
                .unwrap();
        }
        let delivery = writer.finish().unwrap();
        let bytes = delivery.payload.capacity() as u64;
        assert!(result.live_memory_bytes() > before + bytes);
        drop(table);
        assert_eq!(result.live_memory_bytes(), before + bytes);
        drop(delivery);
        assert_eq!(result.live_memory_bytes(), before);
    }

    #[test]
    fn refused_select_buffer_restarts_the_dictionary_and_returns_all_credit() {
        let ds = dataset();
        let mut options = qopts();
        options.max_memory_bytes = Some(3 << 20);
        let opts = options
            .to_options(
                &Labels::default(),
                Arc::new(std::sync::atomic::AtomicBool::new(false)),
            )
            .unwrap();
        let result = sparkles::sparql::query(ds.head(), "SELECT * WHERE {}", &opts).unwrap();
        let budget = result.output_budget();
        let before = result.live_memory_bytes();
        let term = Term::Literal(Literal::new_simple_literal("x".repeat(2 << 20)));
        // Decoding alone fits. Encoding the same oversized row concurrently does not.
        drop(budget.copy_term(term.as_ref()).unwrap());
        let pool = encode::TermBudget::new(2);
        let mut table = encode::TermTable::shared(&pool);
        let mut first = encode::RowWriter::new(&mut table, 1);
        let cell = first.default_graph(0);
        first.push_row(&[cell]);
        first.finish();
        assert_eq!(pool.used(), 1);
        {
            let mut writer = encode::SelectWriter::new(&mut table, 2);
            writer.admit(budget.clone()).unwrap();
            let error = writer
                .row(
                    |col| Ok(Some(col as u64 + 1)),
                    |col, _| {
                        if col == 0 {
                            budget.copy_term(iri("short").as_ref()).map(Some)
                        } else {
                            budget.copy_term(term.as_ref()).map(Some)
                        }
                    },
                    &|_| None,
                )
                .unwrap_err();
            assert_eq!(FfiError::from(error).kind(), ErrorKind::BudgetExceeded);
        }
        assert_eq!(result.live_memory_bytes(), before);
        assert_eq!(pool.used(), 0);
        let batch = encode::RowWriter::new(&mut table, 1).finish();
        assert_ne!(batch[1] & FLAG_RESTART, 0);
        assert_eq!(pool.used(), 0);
    }

    #[test]
    fn select_cells_and_final_vector_are_admitted_before_allocation() {
        let ds = dataset();
        let opts = sparkles::sparql::QueryOptions {
            max_memory_bytes: Some(1 << 20),
            ..Default::default()
        };
        let result = sparkles::sparql::query(ds.head(), "SELECT * WHERE {}", &opts).unwrap();
        let before = result.live_memory_bytes();
        for columns in [16000, 40000] {
            let mut table = encode::TermTable::new(1);
            let mut writer = encode::SelectWriter::new(&mut table, columns);
            writer.admit(result.output_budget()).unwrap();
            let mut write = || writer.row(|_| Ok(None), |_, _| unreachable!(), &|_| None);
            // Four rows fill the admitted cells. A fifth needs both old and new
            // arrays or the final copy can no longer be admitted.
            for _ in 0..4 {
                write().unwrap();
            }
            let error = if columns == 16000 {
                write().unwrap();
                write().unwrap();
                write().unwrap();
                write().unwrap();
                let error = write().unwrap_err();
                drop(writer);
                error
            } else {
                writer.finish().unwrap_err()
            };
            assert_eq!(FfiError::from(error).kind(), ErrorKind::BudgetExceeded);
            assert_eq!(result.live_memory_bytes(), before);
        }
    }

    #[test]
    fn competing_results_return_their_dictionary_credit_on_close() {
        let mut options = opts(BlankNodeMode::Transaction);
        options.term_cache_size = 3;
        let ds = FfiDataset::memory(options);
        for s in ["a", "b", "c"] {
            add(&ds, s);
        }
        let open = || {
            ds.prepare_query("SELECT ?s ?o { ?s ?p ?o }".into(), qopts())
                .unwrap()
        };
        let first = open();
        let second = open();
        assert!(!first.execute(1).unwrap().done);
        assert_eq!(ds.inner.term_budget.used(), 2);
        assert!(!second.execute(1).unwrap().done);
        assert_eq!(ds.inner.term_budget.used(), 2);
        first.release();
        assert_eq!(ds.inner.term_budget.used(), 0);
        assert_ne!(second.next_batch(1).unwrap().batch[1] & FLAG_RESTART, 0);
        assert_eq!(ds.inner.term_budget.used(), 2);
        drop(second);
        assert_eq!(ds.inner.term_budget.used(), 0);
    }

    #[test]
    fn rejects_duplicate_aliases_and_extra_encoded_terms() {
        let ds = dataset();
        let p = ds.prepare_plan("ASK { ?s ?p ?o }".into(), qopts()).unwrap();
        let mut values = encoded_iri("urn:a");
        values.extend(encoded_iri("urn:b"));
        for names in [vec!["?s".into(), "$s".into()], vec!["s".into()], vec![]] {
            assert!(p.bind(names, values.clone(), None, None).is_err());
        }
    }

    #[test]
    fn staged_source_uses_the_supplied_base_and_checks_control_before_open() {
        let ds = dataset();
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), "<a> <p> <o> .").unwrap();
        let path = file.path().to_str().unwrap().to_owned();
        let receipt = ds
            .load_staged(
                path.clone(),
                "ttl".into(),
                Some("http://ex.org/".into()),
                FfiOperation::new(None),
            )
            .unwrap();
        assert_eq!(receipt.commit.inserted, 1);
        assert!(
            ds.contains(pattern(G::Default, Some(&iri("a")), None, None))
                .unwrap()
        );
        drop(file);
        let op = FfiOperation::new(None);
        op.cancel();
        assert_eq!(
            ds.load_staged(path, "ttl".into(), None, op)
                .unwrap_err()
                .kind(),
            ErrorKind::Cancelled
        );
    }

    #[test]
    fn cancel_between_eager_batches_discards_rows_and_credit() {
        let ds = FfiDataset::memory(opts(BlankNodeMode::Transaction));
        add(&ds, "a");
        add(&ds, "b");
        for text in [
            "SELECT * WHERE { ?s ?p ?o }",
            "CONSTRUCT WHERE { ?s ?p ?o }",
        ] {
            let q = ds.prepare_query(text.into(), qopts()).unwrap();
            assert!(!q.execute(1).unwrap().done);
            assert!(ds.inner.term_budget.used() > 0);
            q.cancel();
            assert_eq!(
                q.next_batch(1).err().expect("cancelled batch").kind(),
                ErrorKind::Cancelled
            );
            assert_eq!(ds.inner.term_budget.used(), 0);
            assert!(q.next_batch(1).unwrap().done);
        }
    }
}

#[test]
fn job_worker_operations_keep_their_error_codes_and_need_a_writable_dataset() {
    let call = |ds: &FfiDataset, op: &str, args: serde_json::Value| {
        ds.dataset_operation(
            op.into(),
            serde_json::to_vec(&args).unwrap(),
            FfiOperation::new(None),
        )
        .map(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).unwrap())
    };
    let ds = FfiDataset::memory(opts(BlankNodeMode::Transaction));
    call(
        &ds,
        "jobs.configure",
        serde_json::json!({"settings": {"format": 1, "profile": 1, "enabled": true,
            "definitions": {"collect": {"kind": "quads", "graphs": ["urn:g"]}}}}),
    )
    .unwrap();
    call(
        &ds,
        "jobs.submit",
        serde_json::json!({"definition": "collect", "payload": {}, "idempotencyKey": "k"}),
    )
    .unwrap();
    let lease = call(&ds, "jobs.claim", serde_json::json!({})).unwrap();
    let FfiError::Engine { kind, code, .. } = call(
        &ds,
        "jobs.renew",
        serde_json::json!({"run": lease["run"], "token": "wrong"}),
    )
    .unwrap_err();
    assert_eq!(kind, ErrorKind::Conflict);
    assert_eq!(code.as_deref(), Some("lease-lost"));

    let read_only = FfiDataset::memory(DatasetOptions {
        read_only: true,
        ..opts(BlankNodeMode::Transaction)
    });
    assert_eq!(
        call(&read_only, "jobs.claim", serde_json::json!({}))
            .unwrap_err()
            .kind(),
        ErrorKind::NotPermitted
    );
}

/// Kept ids answer for the snapshot they are probed on: an unknown term is looked up again
/// once a commit has added terms, and a term that a commit added is unknown to an older
/// snapshot of the generation.
#[test]
fn kept_term_ids_answer_for_the_snapshot_they_are_probed_on() {
    let ds = FfiDataset::memory(opts(BlankNodeMode::Dataset));
    let (s, p, o) = (iri("s"), iri("p"), iri("o"));
    let add = |s: &Term| {
        let w = ds.begin_write(None, true).unwrap().unwrap();
        let mut b = Vec::new();
        op(&mut b, true, None, s, &p, &o);
        w.apply(b).unwrap();
        w.commit().unwrap();
    };
    let resolve = |snap: &Arc<sparkles::store::Snapshot>, s: &Term| {
        let labels = ds.inner.labels();
        let mut kept = [0i64; 6];
        let found = ds
            .reader(snap, &labels)
            .resolve_terms(&pattern(G::Default, Some(s), Some(&p), Some(&o)), &mut kept)
            .unwrap();
        let [uid, added, ids @ ..] = kept.map(|v| v as u64);
        assert_ne!(uid, 0);
        (found, uid, added, ids.map(sparkles::id::Id))
    };
    let probe = |snap: &sparkles::store::Snapshot,
                 (_, uid, added, ids): &(bool, u64, u64, [sparkles::id::Id; 4])| {
        crate::read::contains_terms(snap, *uid, *added, ids).unwrap()
    };
    add(&s);
    let before = ds.head();
    let later = iri("later");
    let unknown = resolve(&before, &later);
    assert!(!unknown.0);
    assert_eq!(probe(&before, &unknown), Some(false));
    add(&later);
    let after = ds.head();
    assert_eq!(probe(&after, &unknown), None);
    let known = resolve(&after, &later);
    assert!(known.0);
    assert_eq!(probe(&after, &known), Some(true));
    assert_eq!(probe(&before, &known), Some(false));
    assert_eq!(probe(&before, &unknown), Some(false));
    // ids that no term of a quad has are refused, whatever the caller sends
    let (_, uid, added, ids) = known;
    for (i, bad) in [
        (0, 0),
        (1, 1 << 60),
        (2, 5 << 60),
        (3, 8 << 60),
        (0, 3 << 60),
    ] {
        let mut ids = ids;
        ids[i] = sparkles::id::Id(bad);
        assert_eq!(probe(&after, &(true, uid, added, ids)), None, "{i} {bad:x}");
    }
}

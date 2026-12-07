//! Paged publication: bounded page copies, pinned readers, ordered and width-zero
//! tables, refusal and the release of shared page charges.

use super::*;
use sparkles_core::error::BudgetKind;
use sparkles_core::sparql::viewsvc::ViewPageBuilder;
use sparkles_core::sparql::{QueryOptions, parse_query, update};
use sparkles_core::store::StoreOptions;
use std::sync::atomic::Ordering;

const ROWS: usize = 10 * VIEW_PAGE_ROWS + 300;
const XSD_INT: &str = "http://www.w3.org/2001/XMLSchema#integer";

fn store_with(rows: usize) -> Store {
    let store = Store::in_memory(StoreOptions::default());
    let mut nt = String::new();
    for i in 0..rows {
        nt.push_str(&format!("<urn:s{i}> <urn:p> \"{i}\"^^<{XSD_INT}> .\n"));
    }
    store
        .load(&[sparkles_core::io::Source::from_bytes(
            nt.into_bytes(),
            sparkles_core::io::RdfFormat::NTriples,
            None,
        )])
        .unwrap();
    store
}

fn circuit(store: &Store, text: &str, published: Option<&Arc<AtomicU64>>) -> Circuit {
    let parsed = parse_query(text, None, &[]).unwrap();
    let mut c = Circuit::new(super::super::compile::compile(&parsed, None).unwrap(), None);
    c.set_version_pool(published.cloned()).unwrap();
    c.build(store.snapshot(), &Control::none()).unwrap();
    c
}

fn run(store: &Store, c: &mut Circuit, text: &str) -> Result<Advance> {
    update::update(store, text, &QueryOptions::default()).unwrap();
    let d = DeltaSet::read(store, c.applied, &Control::none());
    assert!(d.complete);
    c.advance(&d, &Control::none())
}

fn version(c: &Circuit) -> Arc<ViewVersion> {
    c.version.clone().expect("a published version")
}

/// The pages of `new` that are not shared with `old`.
fn copied(old: &ViewTable, new: &ViewTable) -> usize {
    new.pages()
        .iter()
        .filter(|p| !old.pages().iter().any(|q| Arc::ptr_eq(p, q)))
        .count()
}

fn sorted_ids(table: &ViewTable) -> Vec<(Vec<Id>, i64)> {
    let mut rows: Vec<_> = table.iter().map(|(r, w)| (r.to_vec(), w)).collect();
    rows.sort();
    rows
}

fn sorted_terms(version: &ViewVersion) -> Vec<(Vec<Option<oxrdf::Term>>, i64)> {
    let mut rows = version.to_view_rows().rows;
    rows.sort_by_key(|r| format!("{r:?}"));
    rows
}

/// The published table holds exactly the result's rows of positive weight, its pages
/// are full but the last, and the index finds every row at its place.
fn check_unordered(c: &Circuit) {
    let v = version(c);
    let mut expected: Vec<(Vec<Id>, i64)> = c
        .result
        .iter()
        .filter(|&(_, w)| w > 0)
        .map(|(r, w)| (r.to_vec(), w))
        .collect();
    expected.sort();
    assert_eq!(sorted_ids(&v.table), expected);
    assert_eq!(
        v.table.total_rows,
        expected.iter().map(|&(_, w)| w as u64).sum::<u64>()
    );
    let pages = v.table.pages();
    for (i, p) in pages.iter().enumerate() {
        assert!(!p.is_empty());
        if i + 1 < pages.len() {
            assert_eq!(
                p.len(),
                VIEW_PAGE_ROWS,
                "page {i} of an unordered table is full"
            );
        }
    }
    // a table of one page is published whole and keeps no index unless it shrank
    // from a larger one
    let Some(index) = c.slots.as_ref() else {
        assert!(
            v.table.len() <= VIEW_PAGE_ROWS,
            "a table of several pages has an index"
        );
        return;
    };
    assert!(index.describes(&v.table));
    assert_eq!(index.len(), v.table.len());
    for slot in 0..v.table.len() {
        assert_eq!(index.find(&v.table, v.table.row(slot).0), Some(slot as u32));
    }
}

/// A fresh circuit at the store's head publishes the same rows.
fn check_fresh(store: &Store, c: &Circuit, text: &str) {
    let fresh = circuit(store, text, None);
    assert_eq!(sorted_terms(&version(c)), sorted_terms(&version(&fresh)));
}

#[test]
fn one_row_insert_weight_change_and_delete_copy_a_bounded_number_of_pages() {
    let store = store_with(ROWS);
    let text = "SELECT ?o WHERE { ?s <urn:p> ?o }";
    let published = Arc::new(AtomicU64::new(0));
    let mut c = circuit(&store, text, Some(&published));
    let v0 = version(&c);
    assert_eq!(v0.table.len(), ROWS);
    assert_eq!(v0.table.pages().len(), ROWS.div_ceil(VIEW_PAGE_ROWS));
    check_unordered(&c);
    let before = sorted_terms(&v0);

    // a new row goes after the last one
    run(
        &store,
        &mut c,
        &format!("INSERT DATA {{ <urn:new> <urn:p> \"{ROWS}\"^^<{XSD_INT}> }}"),
    )
    .unwrap();
    let v1 = version(&c);
    assert_eq!(v1.table.len(), ROWS + 1);
    assert_eq!(copied(&v0.table, &v1.table), 1);
    check_unordered(&c);

    // another copy of a row changes only its weight
    run(
        &store,
        &mut c,
        &format!("INSERT DATA {{ <urn:twin> <urn:p> \"7\"^^<{XSD_INT}> }}"),
    )
    .unwrap();
    let v2 = version(&c);
    assert_eq!(v2.table.len(), ROWS + 1);
    assert_eq!(v2.table.total_rows, v1.table.total_rows + 1);
    assert_eq!(copied(&v1.table, &v2.table), 1);
    check_unordered(&c);

    // a removed row takes the last row in its place
    run(
        &store,
        &mut c,
        &format!("DELETE DATA {{ <urn:s5> <urn:p> \"5\"^^<{XSD_INT}> }}"),
    )
    .unwrap();
    let v3 = version(&c);
    assert_eq!(v3.table.len(), ROWS);
    assert!(copied(&v2.table, &v3.table) <= 2);
    check_unordered(&c);
    check_fresh(&store, &c, text);

    // pinned readers keep their exact versions
    assert_eq!(sorted_terms(&v0), before);
    assert_eq!(v0.table.len(), ROWS);
    assert_eq!(v1.table.len(), ROWS + 1);
    assert_eq!(v2.table.total_rows, ROWS as u64 + 2);

    // each page is charged once, whichever versions share it
    let charged = |vs: &[&Arc<ViewVersion>]| {
        let mut pages: Vec<&Arc<ViewPage>> = Vec::new();
        let mut bytes = 0;
        for v in vs {
            bytes +=
                v.published.as_ref().unwrap().bytes() + v.table.published.as_ref().unwrap().bytes();
            for p in v.table.pages() {
                if !pages.iter().any(|q| Arc::ptr_eq(p, q)) {
                    pages.push(p);
                    bytes += p.published.as_ref().unwrap().bytes();
                }
            }
        }
        bytes
    };
    let shared = v0.published_columns.as_ref().unwrap().bytes() + v0.terms.published_bytes();
    assert!(Arc::ptr_eq(&v0.terms, &v3.terms));
    assert_eq!(
        published.load(Ordering::Relaxed),
        charged(&[&v0, &v1, &v2, &v3]) + shared
    );
    drop((v1, v2));
    assert_eq!(
        published.load(Ordering::Relaxed),
        charged(&[&v0, &v3]) + shared
    );
    drop(v0);
    assert_eq!(published.load(Ordering::Relaxed), v3.published_bytes());
    drop(v3);
    drop(c);
    assert_eq!(published.load(Ordering::Relaxed), 0);
}

#[test]
fn deletes_and_inserts_in_one_pass_fill_places_and_keep_pages_full() {
    let store = store_with(ROWS);
    let text = "SELECT ?s ?o WHERE { ?s <urn:p> ?o }";
    let mut c = circuit(&store, text, None);
    let rounds = [(3, 1), (1, 3), (5, 0), (0, 5), (VIEW_PAGE_ROWS + 7, 2)];
    for (rounds, (deletes, inserts)) in rounds.into_iter().enumerate() {
        let old = version(&c);
        let mut text_update = String::from("DELETE DATA { ");
        for i in 0..deletes {
            let i = rounds * 1500 + i * 2;
            text_update.push_str(&format!("<urn:s{i}> <urn:p> \"{i}\"^^<{XSD_INT}> . "));
        }
        text_update.push_str("} ; INSERT DATA { ");
        for i in 0..inserts {
            text_update.push_str(&format!("<urn:n{rounds}-{i}> <urn:p> <urn:o{i}> . "));
        }
        text_update.push('}');
        run(&store, &mut c, &text_update).unwrap();
        let new = version(&c);
        assert_eq!(new.table.len(), old.table.len() - deletes + inserts);
        check_unordered(&c);
        // holes before the end take rows from the last pages, which a large delete
        // copies or drops
        if deletes + inserts < 16 {
            assert!(
                copied(&old.table, &new.table) <= deletes + inserts + 1,
                "{deletes} deletes and {inserts} inserts copied {} pages",
                copied(&old.table, &new.table)
            );
        }
    }
    check_fresh(&store, &c, text);
}

#[test]
fn an_ordered_window_reuses_pages_around_a_change() {
    let rows = 8 * VIEW_PAGE_ROWS;
    let store = store_with(rows);
    let text = format!(
        "SELECT ?s ?o WHERE {{ ?s <urn:p> ?o }} ORDER BY ?o LIMIT {}",
        rows - 100
    );
    let mut c = circuit(&store, &text, None);
    assert!(c.ordered());
    assert!(c.slots.is_none(), "an ordered table has no index");
    let in_order = |c: &Circuit| {
        let mut rows = Vec::new();
        c.for_each_published_row(&mut |ids, w| rows.push((ids.to_vec(), w)));
        rows
    };
    let table_rows = |v: &ViewVersion| -> Vec<(Vec<Id>, i64)> {
        v.table.iter().map(|(r, w)| (r.to_vec(), w)).collect()
    };
    let v0 = version(&c);
    let before = table_rows(&v0);
    assert_eq!(before, in_order(&c));

    // a row entering the middle shifts every row after it and pushes the last out
    let mid = rows / 2 + 3;
    run(
        &store,
        &mut c,
        &format!("INSERT DATA {{ <urn:mid> <urn:p> \"{mid}\"^^<{XSD_INT}> }}"),
    )
    .unwrap();
    let v1 = version(&c);
    assert_eq!(table_rows(&v1), in_order(&c));
    assert!(
        copied(&v0.table, &v1.table) <= 4,
        "copied {}",
        copied(&v0.table, &v1.table)
    );
    let shared = v1
        .table
        .pages()
        .iter()
        .filter(|p| v0.table.pages().iter().any(|q| Arc::ptr_eq(p, q)))
        .count();
    assert!(shared + 4 >= v0.table.pages().len(), "shared {shared}");

    // a row leaving the middle
    run(
        &store,
        &mut c,
        &format!("DELETE DATA {{ <urn:s100> <urn:p> \"100\"^^<{XSD_INT}> }}"),
    )
    .unwrap();
    let v2 = version(&c);
    assert_eq!(table_rows(&v2), in_order(&c));
    assert!(
        copied(&v1.table, &v2.table) <= 4,
        "copied {}",
        copied(&v1.table, &v2.table)
    );

    // a weight change in place
    run(&store, &mut c, "INSERT DATA { <urn:s9> <urn:q> 1 }").unwrap();
    let v3 = version(&c);
    assert!(Arc::ptr_eq(&v2.table, &v3.table) || copied(&v2.table, &v3.table) == 0);

    // many small changes keep pages from fragmenting
    for i in 0..40 {
        let o = 37 * i + 11;
        run(
            &store,
            &mut c,
            &format!("INSERT DATA {{ <urn:x{i}> <urn:p> \"{o}\"^^<{XSD_INT}> }}"),
        )
        .unwrap();
        assert_eq!(table_rows(&version(&c)), in_order(&c));
    }
    let v4 = version(&c);
    assert!(v4.table.pages().len() <= 2 * rows.div_ceil(VIEW_PAGE_ROWS) + 1);
    for (i, p) in v4.table.pages().iter().enumerate() {
        assert!(
            !p.is_empty() && p.len() <= VIEW_PAGE_ROWS,
            "page {i} holds {}",
            p.len()
        );
    }
    for i in 0..v4.table.len() {
        let (ids, w) = v4.table.row(i);
        let (page, at) = v4.table.locate(i);
        assert_eq!(v4.table.page_start(page) + at, i);
        assert_eq!((ids, w), v4.table.pages()[page].row(v4.table.width, at));
    }
    check_fresh(&store, &c, &text);

    // the pinned first version still reads its rows in its order
    assert_eq!(table_rows(&v0), before);
}

#[test]
fn width_zero_rows_follow_weight_changes_and_an_empty_table() {
    let store = store_with(3);
    // no variables: every solution is the empty row, and its weight counts them
    let text = format!(
        "SELECT * WHERE {{ {{ <urn:s1> <urn:p> \"1\"^^<{XSD_INT}> }} UNION \
         {{ <urn:s2> <urn:p> \"2\"^^<{XSD_INT}> }} UNION {{ <urn:s9> <urn:p> 9 }} }}"
    );
    let published = Arc::new(AtomicU64::new(0));
    let mut c = circuit(&store, &text, Some(&published));
    assert_eq!(c.root.schema.len(), 0);
    let v0 = version(&c);
    assert_eq!((v0.table.len(), v0.table.total_rows), (1, 2));
    assert_eq!(v0.table.row(0), (&[][..], 2));
    check_unordered(&c);

    run(&store, &mut c, "INSERT DATA { <urn:s9> <urn:p> 9 }").unwrap();
    let v1 = version(&c);
    assert_eq!((v1.table.len(), v1.table.total_rows), (1, 3));
    check_unordered(&c);

    let all = format!(
        "DELETE DATA {{ <urn:s1> <urn:p> \"1\"^^<{XSD_INT}> . \
         <urn:s2> <urn:p> \"2\"^^<{XSD_INT}> . <urn:s9> <urn:p> 9 }}"
    );
    run(&store, &mut c, &all).unwrap();
    let v2 = version(&c);
    assert!(v2.table.is_empty() && v2.table.pages().is_empty());
    assert_eq!(v2.table.total_rows, 0);
    check_unordered(&c);

    run(&store, &mut c, "INSERT DATA { <urn:s9> <urn:p> 9 }").unwrap();
    let v3 = version(&c);
    assert_eq!((v3.table.len(), v3.table.total_rows), (1, 1));
    check_unordered(&c);
    check_fresh(&store, &c, &text);

    assert_eq!((v0.table.total_rows, v1.table.total_rows), (2, 3));
    drop((v0, v1, v2, v3));
    assert_eq!(published.load(Ordering::Relaxed), c.published_bytes());
    drop(c);
    assert_eq!(published.load(Ordering::Relaxed), 0);
}

#[test]
fn an_empty_view_publishes_no_pages_and_grows_from_them() {
    let store = Store::in_memory(StoreOptions::default());
    let text = "SELECT ?s ?o WHERE { ?s <urn:p> ?o }";
    let mut c = circuit(&store, text, None);
    let v0 = version(&c);
    assert!(v0.table.is_empty() && v0.table.pages().is_empty());
    check_unordered(&c);
    run(&store, &mut c, "INSERT DATA { <urn:a> <urn:p> <urn:b> }").unwrap();
    assert_eq!(version(&c).table.len(), 1);
    check_unordered(&c);
    run(&store, &mut c, "DELETE DATA { <urn:a> <urn:p> <urn:b> }").unwrap();
    assert!(version(&c).table.is_empty());
    check_unordered(&c);
}

#[test]
fn a_refused_publication_keeps_the_version_and_index() {
    let store = store_with(ROWS);
    let text = "SELECT ?o WHERE { ?s <urn:p> ?o }";
    for pooled in [false, true] {
        let pool = QueryPool::new(64 << 20);
        let published = pooled.then(|| Arc::new(AtomicU64::new(0)));
        let parsed = parse_query(text, None, &[]).unwrap();
        let mut c = Circuit::new(super::super::compile::compile(&parsed, None).unwrap(), None);
        c.set_pool(Some(pool.clone()), Some(pool.work_parent()));
        c.set_version_pool(published.clone()).unwrap();
        c.build(store.snapshot(), &Control::none()).unwrap();
        let v0 = version(&c);
        let counted = published.as_ref().map(|p| p.load(Ordering::Relaxed));
        // a weight change grows no state, so the pass fits in a few KiB of the shared
        // pool while the copied page of 1024 rows does not
        let page = ViewPage::bytes_for(1, VIEW_PAGE_ROWS);
        assert!(page > 8 << 10);
        let limit = Some(c.bytes() + 4096);
        c.max_memory_bytes = limit;
        c.set_local_limit(limit);
        let attempts = c.version_publish_attempts;
        let allocs = c.version_allocs;
        let res = run(
            &store,
            &mut c,
            &format!("INSERT DATA {{ <urn:twin{pooled}> <urn:p> \"7\"^^<{XSD_INT}> }}"),
        );
        assert!(
            matches!(&res, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory),
            "{:?}",
            res.map(|_| ())
        );
        assert_eq!(c.version_publish_attempts, attempts + 1);
        assert_eq!(c.version_allocs, allocs, "refused before allocating");
        assert!(Arc::ptr_eq(&version(&c), &v0));
        assert!(c.slots.as_ref().is_some_and(|ix| ix.describes(&v0.table)));
        assert_eq!(
            published.as_ref().map(|p| p.load(Ordering::Relaxed)),
            counted
        );
        drop(v0);
        drop(c);
        assert_eq!(pool.granted(), 0);
        if let Some(p) = &published {
            assert_eq!(p.load(Ordering::Relaxed), 0);
        }
    }
}

#[test]
fn an_incremental_publication_admits_exactly_what_it_allocates() {
    let store = store_with(ROWS);
    let text = "SELECT ?s ?o WHERE { ?s <urn:p> ?o }";
    let pool = QueryPool::new(64 << 20);
    let published = Arc::new(AtomicU64::new(0));
    let parsed = parse_query(text, None, &[]).unwrap();
    let mut c = Circuit::new(super::super::compile::compile(&parsed, None).unwrap(), None);
    c.set_pool(Some(pool.clone()), Some(pool.work_parent()));
    c.set_version_pool(Some(published.clone())).unwrap();
    c.build(store.snapshot(), &Control::none()).unwrap();
    drop(c.drain_retired());
    assert_eq!(c.budget.live_credit() + c.published_bytes(), c.bytes());
    let v0 = version(&c);
    run(&store, &mut c, "INSERT DATA { <urn:a> <urn:p> <urn:b> }").unwrap();
    drop(c.drain_retired());
    // the new version's pages each carry one charge, shared ones included
    assert_eq!(c.budget.live_credit() + c.published_bytes(), c.bytes());
    let v1 = version(&c);
    let shared: u64 = v1
        .table
        .pages()
        .iter()
        .filter(|p| v0.table.pages().iter().any(|q| Arc::ptr_eq(p, q)))
        .map(|p| p.published.as_ref().unwrap().bytes())
        .sum();
    assert!(shared > 0);
    let only_old = v0.published_bytes()
        - shared
        - v0.terms.published_bytes()
        - v0.published_columns.as_ref().unwrap().bytes();
    assert_eq!(
        published.load(Ordering::Relaxed),
        v1.published_bytes() + only_old
    );
    let granted = pool.granted();
    drop(v0);
    assert_eq!(published.load(Ordering::Relaxed), v1.published_bytes());
    assert_eq!(pool.granted(), granted - only_old);
    drop(v1);
    drop(c);
    assert_eq!(pool.granted(), 0);
    assert_eq!(published.load(Ordering::Relaxed), 0);
}

#[test]
fn a_generation_switch_publishes_every_row_and_keeps_old_readers() {
    let store = store_with(3 * VIEW_PAGE_ROWS);
    let text = "SELECT ?s ?o WHERE { ?s <urn:p> ?o }";
    let mut c = circuit(&store, text, None);
    let v0 = version(&c);
    let before = sorted_terms(&v0);
    update::update(
        &store,
        "INSERT DATA { <urn:fresh> <urn:p> \"new\" }",
        &QueryOptions::default(),
    )
    .unwrap();
    store.compact().unwrap();
    let d = DeltaSet::read(&store, c.applied, &Control::none());
    c.advance(&d, &Control::none()).unwrap();
    let v1 = version(&c);
    assert_eq!(copied(&v0.table, &v1.table), v1.table.pages().len());
    check_unordered(&c);
    check_fresh(&store, &c, text);
    assert_eq!(
        sorted_terms(&v0),
        before,
        "the pinned reader keeps its terms and rows"
    );

    // incremental publication resumes on the new generation
    run(
        &store,
        &mut c,
        "INSERT DATA { <urn:later> <urn:p> <urn:x> }",
    )
    .unwrap();
    let v2 = version(&c);
    assert_eq!(copied(&v1.table, &v2.table), 1);
    check_unordered(&c);
    check_fresh(&store, &c, text);
}

#[test]
fn checkpoint_restore_publishes_the_maintained_rows() {
    let store = store_with(ROWS);
    for text in [
        "SELECT ?o WHERE { ?s <urn:p> ?o }",
        "SELECT ?s ?o WHERE { ?s <urn:p> ?o } ORDER BY DESC(?o) LIMIT 5000",
    ] {
        let mut c = circuit(&store, text, None);
        for i in 0..20 {
            run(
                &store,
                &mut c,
                &format!(
                    "DELETE DATA {{ <urn:s{i}> <urn:p> \"{i}\"^^<{XSD_INT}> }} ; \
                     INSERT DATA {{ <urn:t{i}> <urn:p> \"{}\"^^<{XSD_INT}> }}",
                    i * 500
                ),
            )
            .unwrap();
        }
        let snap = store.snapshot();
        let body = c.encode(&snap).unwrap();
        let parsed = parse_query(text, None, &[]).unwrap();
        let mut restored =
            Circuit::new(super::super::compile::compile(&parsed, None).unwrap(), None);
        restored.decode(&body, &snap).unwrap();
        let (a, b) = (version(&c), version(&restored));
        if c.ordered() {
            let rows = |v: &ViewVersion| v.to_view_rows().rows;
            assert_eq!(rows(&a), rows(&b), "{text}");
        } else {
            assert_eq!(sorted_terms(&a), sorted_terms(&b), "{text}");
            check_unordered(&restored);
        }
        check_fresh(&store, &c, text);
    }
}

#[test]
fn a_fresh_index_has_the_projected_size() {
    for rows in [0, 1, 3, 7, 8, 100, 1000, 1024, 5000] {
        let mut pages = Vec::new();
        let mut page = ViewPageBuilder::with_capacity(1, VIEW_PAGE_ROWS);
        for i in 0..rows {
            page.push(&[Id(i as u64)], 1);
            if page.len() == VIEW_PAGE_ROWS {
                let full =
                    std::mem::replace(&mut page, ViewPageBuilder::with_capacity(1, VIEW_PAGE_ROWS));
                pages.push(Arc::new(full.finish()));
            }
        }
        if !page.is_empty() {
            pages.push(Arc::new(page.finish()));
        }
        let table = Arc::new(ViewTable::from_pages(1, pages));
        let index = SlotIndex::build(&table).unwrap();
        assert_eq!(index.bytes(), SlotIndex::bytes_for(rows), "{rows} rows");
    }
}

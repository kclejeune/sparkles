//! Paged publication: bounded page copies, pinned readers, ordered and width-zero
//! tables, refusal and the release of shared page charges.

use super::*;
use sparkles_core::error::BudgetKind;
use sparkles_core::sparql::viewsvc::ViewPageBuilder;
use sparkles_core::sparql::{QueryOptions, parse_query, update};
use sparkles_core::store::StoreOptions;
use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::Ordering;

const ROWS: usize = 10 * VIEW_PAGE_ROWS + 300;
const XSD_INT: &str = "http://www.w3.org/2001/XMLSchema#integer";

fn store_with(rows: usize) -> Store {
    store_of((0..rows).map(|i| (format!("s{i}"), i)))
}

/// A store holding `<urn:{s}> <urn:p> v` for each subject and integer value.
fn store_of(rows: impl Iterator<Item = (String, usize)>) -> Store {
    let store = Store::in_memory(StoreOptions::default());
    let mut nt = String::new();
    for (s, v) in rows {
        nt.push_str(&format!("<urn:{s}> <urn:p> \"{v}\"^^<{XSD_INT}> .\n"));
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
    // a table of one page is published whole and keeps no index
    let Some(index) = c.slots.as_ref() else {
        assert!(
            v.table.len() <= VIEW_PAGE_ROWS,
            "a table of several pages has an index"
        );
        return;
    };
    assert!(
        v.table.len() > VIEW_PAGE_ROWS,
        "a table of one page has no index"
    );
    assert!(index.describes(&v.table));
    assert_eq!(index.len(), v.table.len());
    assert!(
        index.bytes() <= 4 * SlotIndex::bytes_for(v.table.len()),
        "an index of {} bytes for {} rows",
        index.bytes(),
        v.table.len()
    );
    for slot in 0..v.table.len() {
        assert_eq!(index.find(&v.table, v.table.row(slot).0), Some(slot as u32));
    }
}

/// The rows of an ordered circuit, which its published table holds in the same order.
fn in_order(c: &Circuit) -> Vec<(Vec<Id>, i64)> {
    let mut rows = Vec::new();
    c.for_each_published_row(&mut |ids, w| rows.push((ids.to_vec(), w)));
    rows
}

fn table_rows(table: &ViewTable) -> Vec<(Vec<Id>, i64)> {
    table.iter().map(|(r, w)| (r.to_vec(), w)).collect()
}

/// The table after `old` that a circuit without the window's moves publishes, which it
/// plans by comparing the rows with the pages.
fn compared_table(old: &Arc<ViewTable>, c: &Circuit) -> ViewTable {
    let mut planner = OrderedPlanner::new(old);
    c.for_each_published_row(&mut |ids, n| planner.push(ids, n));
    let place = Cell::default();
    planner
        .finish(old)
        .apply(|pos, f| c.for_published_rows_from(pos, &place, f), Arc::new)
}

/// The moves and the comparison of the rows lead from `old` to equal tables that copy
/// the same number of pages.
fn check_compared(old: &ViewVersion, c: &Circuit) {
    let new = version(c);
    let compared = compared_table(&old.table, c);
    assert_eq!(table_rows(&new.table), in_order(c));
    assert_eq!(table_rows(&compared), in_order(c));
    assert_eq!(
        copied(&old.table, &compared),
        copied(&old.table, &new.table)
    );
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
    let v0 = version(&c);
    let before = table_rows(&v0.table);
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
    assert_eq!(table_rows(&v1.table), in_order(&c));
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
    assert_eq!(table_rows(&v2.table), in_order(&c));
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
        assert_eq!(table_rows(&version(&c).table), in_order(&c));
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
    assert!(
        ViewTable::needs_starts(v4.table.pages().iter().map(|p| p.len())),
        "the changes left pages of several lengths"
    );
    let mut pos = sparkles_core::sparql::viewsvc::ViewPos::default();
    for i in 0..v4.table.len() {
        let (ids, w) = v4.table.row(i);
        let (page, at) = v4.table.locate(i);
        assert_eq!(v4.table.page_start(page) + at, i);
        assert_eq!((ids, w), v4.table.pages()[page].row(v4.table.width, at));
        // a sequential reader steps through the pages to the same rows
        assert!(!v4.table.read_all(pos));
        assert_eq!(v4.table.next_row(&mut pos), Some((ids, w)));
    }
    assert!(v4.table.read_all(pos));
    assert_eq!(v4.table.next_row(&mut pos), None);
    check_fresh(&store, &c, &text);

    // the pinned first version still reads its rows in its order
    assert_eq!(table_rows(&v0.table), before);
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
fn a_refused_publication_keeps_the_version_and_publishes_every_row_next() {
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
        // Operator state may be dirty, so retries still rebuild the index.
        assert!(c.version_stale && c.slots.is_none());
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

    // DISTINCT may have changed its weights before publication failed.
    // A retry must recover both values from the store.
    let text = "SELECT DISTINCT ?o WHERE { ?s <urn:p> ?o }";
    for pooled in [false, true] {
        let pool = QueryPool::new(64 << 20);
        let published = pooled.then(|| Arc::new(AtomicU64::new(0)));
        let parsed = parse_query(text, None, &[]).unwrap();
        let mut c = Circuit::new(super::super::compile::compile(&parsed, None).unwrap(), None);
        c.set_pool(Some(pool.clone()), Some(pool.work_parent()));
        c.set_version_pool(published.clone()).unwrap();
        c.build(store.snapshot(), &Control::none()).unwrap();
        let v0 = version(&c);
        assert!(v0.table.pages().len() > 1 && c.slots.is_some());
        let limit = Some(c.bytes() + 4096);
        c.max_memory_bytes = limit;
        c.set_local_limit(limit);
        let allocs = c.version_allocs;
        let first = format!("<urn:first{pooled}> <urn:p> \"first{pooled}\" ");
        let res = run(&store, &mut c, &format!("INSERT DATA {{ {first} }}"));
        assert!(
            matches!(&res, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory),
            "{:?}",
            res.map(|_| ())
        );
        assert_eq!(c.version_allocs, allocs, "the publication was refused");
        assert!(Arc::ptr_eq(&version(&c), &v0));
        assert!(c.version_stale && c.slots.is_none());
        assert_eq!(
            c.result.len(),
            v0.table.len(),
            "the refused pass left the committed result intact"
        );

        c.max_memory_bytes = None;
        c.set_local_limit(None);
        run(
            &store,
            &mut c,
            &format!("INSERT DATA {{ <urn:second{pooled}> <urn:p> \"second{pooled}\" }}"),
        )
        .unwrap();
        let v1 = version(&c);
        assert!(!c.version_stale);
        assert_eq!(v1.table.len(), v0.table.len() + 2, "both new values");
        let terms = sorted_terms(&v1);
        for value in [format!("first{pooled}"), format!("second{pooled}")] {
            let term = Some(oxrdf::Term::from(oxrdf::Literal::new_simple_literal(value)));
            assert!(
                terms
                    .iter()
                    .any(|(row, _)| row == std::slice::from_ref(&term))
            );
        }
        check_unordered(&c);
        check_fresh(&store, &c, text);
        // incremental publication resumes from the version made whole
        run(
            &store,
            &mut c,
            &format!("INSERT DATA {{ <urn:third{pooled}> <urn:p> \"third{pooled}\" }}"),
        )
        .unwrap();
        assert_eq!(copied(&v1.table, &version(&c).table), 1);
        check_unordered(&c);
        check_fresh(&store, &c, text);
    }
}

#[test]
fn replacing_rows_at_an_index_capacity_boundary_reuses_its_allocation() {
    // 7168 rows fill a hash table of 8192 buckets exactly
    let rows = 7 * VIEW_PAGE_ROWS;
    assert_eq!(
        sparkles_budget::sizes::table_capacity(rows),
        rows,
        "the view sits at a capacity boundary"
    );
    let store = store_with(rows);
    let text = "SELECT ?s ?o WHERE { ?s <urn:p> ?o }";
    let mut c = circuit(&store, text, None);
    let (serial, bytes) = {
        let index = c.slots.as_ref().expect("an index");
        (index.serial, index.bytes())
    };
    assert_eq!(bytes, SlotIndex::bytes_for(rows));
    let batch = 200;
    for pass in 0..rows / batch {
        let mut text_update = String::from("DELETE DATA { ");
        for k in 0..batch {
            let i = pass * batch + k;
            text_update.push_str(&format!("<urn:s{i}> <urn:p> \"{i}\"^^<{XSD_INT}> . "));
        }
        text_update.push_str("} ; INSERT DATA { ");
        for k in 0..batch {
            text_update.push_str(&format!("<urn:r{pass}-{k}> <urn:p> <urn:o{k}> . "));
        }
        text_update.push('}');
        run(&store, &mut c, &text_update).unwrap();
        assert_eq!(version(&c).table.len(), rows);
        let index = c.slots.as_ref().expect("an index");
        assert_eq!(index.serial, serial, "pass {pass} built a new index");
        assert_eq!(index.bytes(), bytes);
        check_unordered(&c);
    }
    let index = c.slots.as_ref().unwrap();
    assert!(index.refills <= 1, "{} refills", index.refills);
    check_fresh(&store, &c, text);
}

#[test]
fn an_index_without_room_for_new_rows_refills_its_allocation() {
    let row = |i: usize| -> Row { Box::new([Id(i as u64)]) };
    let rows = 7 * VIEW_PAGE_ROWS;
    let mut result = ZSet::new();
    for i in 0..rows {
        result.add(row(i), 1);
    }
    let fill = |result: &ZSet| {
        let mut ids: Vec<_> = result.iter().map(|(r, w)| (r.to_vec(), w)).collect();
        ids.sort();
        ids
    };
    let mut table = Arc::new(published::fresh_table(
        1,
        rows,
        |f| {
            for (r, w) in result.iter() {
                f(r, w);
            }
        },
        Arc::new,
    ));
    let mut index = SlotIndex::build(&table);
    let serial = index.as_ref().unwrap().serial;
    let mut next = rows;
    let mut pass = |table: &mut Arc<ViewTable>,
                    index: &mut Option<SlotIndex>,
                    result: &mut ZSet,
                    delete: std::ops::Range<usize>,
                    insert: usize| {
        let mut changes: Changes = delete.map(|i| (row(i), -1)).collect();
        changes.extend((next..next + insert).map(|i| (row(i), 1)));
        next += insert;
        let plan = SlotPlan::new(table, index.as_ref().unwrap(), &changes, result).unwrap();
        for (r, w) in &changes {
            result.add(r.clone(), *w);
        }
        assert_eq!(
            plan.index_alloc_bytes(),
            0,
            "the index keeps its allocation"
        );
        *table = plan.apply(index, Arc::new, Arc::new);
        let ix = index.as_ref().unwrap();
        assert_eq!(ix.serial, serial);
        assert_eq!(ix.len(), table.len());
        for slot in 0..table.len() {
            assert_eq!(ix.find(table, table.row(slot).0), Some(slot as u32));
        }
        assert_eq!(fill(result), sorted_ids(table));
        ix.refills
    };
    // new rows fill the room the index was built with
    assert_eq!(pass(&mut table, &mut index, &mut result, 0..0, 5532), 0);
    // more new rows than the room left, in a table its allocation still holds
    assert_eq!(pass(&mut table, &mut index, &mut result, 0..1800, 1700), 1);
    assert_eq!(table.len(), 12_600);
}

#[test]
fn a_view_that_shrinks_releases_its_index() {
    let rows = 8 * VIEW_PAGE_ROWS;
    let store = store_with(rows);
    let text = "SELECT ?s ?o WHERE { ?s <urn:p> ?o }";
    let mut c = circuit(&store, text, None);
    let first = c.slots.as_ref().expect("an index");
    let (serial, bytes) = (first.serial, first.bytes());
    let mut gone = 0;
    let mut delete = |c: &mut Circuit, n: usize| {
        let mut text_update = String::from("DELETE DATA { ");
        for i in gone..gone + n {
            text_update.push_str(&format!("<urn:s{i}> <urn:p> \"{i}\"^^<{XSD_INT}> . "));
        }
        text_update.push('}');
        gone += n;
        run(&store, c, &text_update).unwrap();
        check_unordered(c);
        version(c).table.len()
    };
    // passes below the share of rows that publishes a view whole
    for _ in 0..6 {
        assert!(delete(&mut c, VIEW_PAGE_ROWS) > VIEW_PAGE_ROWS);
        assert_eq!(c.slots.as_ref().unwrap().serial, serial);
    }
    // an index four times larger than a fresh one is built again smaller
    assert_eq!(delete(&mut c, 948), 1100);
    let index = c.slots.as_ref().expect("an index");
    assert_ne!(index.serial, serial);
    assert_eq!(index.bytes(), SlotIndex::bytes_for(1100));
    assert!(index.bytes() * 4 < bytes);
    // a view of one page drops its index
    assert_eq!(delete(&mut c, 100), 1000);
    assert!(c.slots.is_none());
    assert_eq!(delete(&mut c, 1000), 0);
    assert!(c.slots.is_none());
    check_fresh(&store, &c, text);
}

#[test]
fn ordered_pages_that_start_alike_are_reused_in_order() {
    // every page of the projected window starts with the value 0, while the hidden sort
    // key tells the rows apart
    let rows = 8 * VIEW_PAGE_ROWS;
    let value = |i: usize| {
        if i.is_multiple_of(VIEW_PAGE_ROWS) {
            0
        } else {
            i
        }
    };
    let store = store_of((0..rows).map(|i| (format!("s{i:05}"), value(i))));
    let text = format!("SELECT ?v WHERE {{ ?s <urn:p> ?v }} ORDER BY ?s LIMIT {rows}");
    let mut c = circuit(&store, &text, None);
    assert!(c.ordered());
    let v0 = version(&c);
    assert_eq!(v0.table.pages().len(), 8);
    let last = rows - 1;
    run(
        &store,
        &mut c,
        &format!(
            "DELETE DATA {{ <urn:s{last:05}> <urn:p> \"{last}\"^^<{XSD_INT}> }} ; \
             INSERT DATA {{ <urn:s{last:05}> <urn:p> \"99999\"^^<{XSD_INT}> }}"
        ),
    )
    .unwrap();
    let v1 = version(&c);
    assert_eq!(v1.table.pages().len(), 8);
    for p in 0..7 {
        assert!(
            Arc::ptr_eq(&v0.table.pages()[p], &v1.table.pages()[p]),
            "page {p} is reused"
        );
    }
    assert_eq!(copied(&v0.table, &v1.table), 1);
    check_compared(&v0, &c);
    check_fresh(&store, &c, &text);
}

#[test]
fn short_ordered_pages_made_neighbours_by_a_delete_merge() {
    // values ten apart leave room for rows between the pages
    let pages = 4;
    let store = store_of((0..pages * VIEW_PAGE_ROWS).map(|i| (format!("s{i}"), 10 * i)));
    let text = "SELECT ?s ?o WHERE { ?s <urn:p> ?o } ORDER BY ?o LIMIT 100000";
    let mut c = circuit(&store, text, None);
    assert!(c.ordered());
    let lens =
        |c: &Circuit| -> Vec<usize> { version(c).table.pages().iter().map(|p| p.len()).collect() };
    let full = VIEW_PAGE_ROWS;
    assert_eq!(lens(&c), vec![full; pages]);
    // one row between each two pages stands alone as a page between them
    let mut text_update = String::from("INSERT DATA { ");
    for k in 1..pages {
        let o = 10 * k * VIEW_PAGE_ROWS - 5;
        text_update.push_str(&format!("<urn:x{k}> <urn:p> \"{o}\"^^<{XSD_INT}> . "));
    }
    text_update.push('}');
    run(&store, &mut c, &text_update).unwrap();
    assert_eq!(lens(&c), vec![full, 1, full, 1, full, 1, full]);
    let v0 = version(&c);
    // removing the full pages between them leaves the single rows side by side
    let mut text_update = String::from("DELETE DATA { ");
    for i in VIEW_PAGE_ROWS..3 * VIEW_PAGE_ROWS {
        let o = 10 * i;
        text_update.push_str(&format!("<urn:s{i}> <urn:p> \"{o}\"^^<{XSD_INT}> . "));
    }
    text_update.push('}');
    run(&store, &mut c, &text_update).unwrap();
    assert_eq!(lens(&c), vec![full, 3, full]);
    let v1 = version(&c);
    assert!(Arc::ptr_eq(&v0.table.pages()[0], &v1.table.pages()[0]));
    assert!(Arc::ptr_eq(&v0.table.pages()[6], &v1.table.pages()[2]));
    check_compared(&v0, &c);
    check_fresh(&store, &c, text);
}

/// Random passes over ordered results with ties, repeated rows, hidden keys and an offset
/// publish the window's rows, share the pages away from the change and read only the rows
/// of the others.
#[test]
fn moves_publish_what_a_comparison_of_the_rows_does() {
    use rand::{RngExt, SeedableRng};
    let rows = 6 * VIEW_PAGE_ROWS;
    for (seed, text) in [
        "SELECT ?s ?o WHERE { ?s <urn:p> ?o } ORDER BY ?o",
        "SELECT ?o WHERE { ?s <urn:p> ?o } ORDER BY ?o",
        "SELECT ?o WHERE { ?s <urn:p> ?o } ORDER BY DESC(?s)",
        "SELECT ?o WHERE { ?s <urn:p> ?o } ORDER BY ?o LIMIT 4000 OFFSET 1500",
    ]
    .into_iter()
    .enumerate()
    {
        let mut rng = rand::rngs::StdRng::seed_from_u64(1295 + seed as u64);
        let value = |i: usize| i / 3;
        let store = store_of((0..rows).map(|i| (format!("s{i:05}"), value(i))));
        let mut c = circuit(&store, text, None);
        assert!(c.ordered());
        let mut live: Vec<(String, usize)> =
            (0..rows).map(|i| (format!("s{i:05}"), value(i))).collect();
        for pass in 0..40 {
            let before = version(&c);
            // most passes change a few rows, some at the edge of a page and some many
            let n = [1, 2, 5, 400][(pass % 8usize).saturating_sub(4)];
            let edge = rng.random_range(1..5usize) * VIEW_PAGE_ROWS;
            let (mut gone, mut come) = (String::new(), String::new());
            for k in 0..n {
                let i = if rng.random_bool(0.5) {
                    (edge + rng.random_range(0..4)).min(live.len() - 1)
                } else {
                    rng.random_range(0..live.len())
                };
                let triple =
                    |(s, v): &(String, usize)| format!("<urn:{s}> <urn:p> \"{v}\"^^<{XSD_INT}> . ");
                if rng.random_bool(0.5) {
                    gone.push_str(&triple(&live.swap_remove(i)));
                }
                let new = (
                    format!("s{:05}x{pass}-{k}", rng.random_range(0..rows)),
                    rng.random_range(0..rows / 3),
                );
                if rng.random_bool(0.6) {
                    come.push_str(&triple(&new));
                    live.push(new);
                }
            }
            run(
                &store,
                &mut c,
                &format!("DELETE DATA {{ {gone} }} ; INSERT DATA {{ {come} }}"),
            )
            .unwrap();
            let v = version(&c);
            assert_eq!(table_rows(&v.table), in_order(&c), "{text}, pass {pass}");
            if !Arc::ptr_eq(&before.table, &v.table) {
                assert!(
                    c.root.ordered().unwrap().window_moves().is_some(),
                    "a pass reports its moves"
                );
                let compared = compared_table(&before.table, &c);
                assert_eq!(table_rows(&compared), in_order(&c), "{text}, pass {pass}");
                if n <= 5 {
                    // each change touches a page, and a short run joins its neighbours
                    let limit = 2 * n + 4;
                    assert!(
                        copied(&before.table, &v.table) <= limit,
                        "{text}, pass {pass} copied {}",
                        copied(&before.table, &v.table)
                    );
                }
            }
        }
        check_fresh(&store, &c, text);
    }
}

/// A pass over a long ordered result reads the rows near its change and none of the
/// others, to maintain it and to publish it.
#[test]
fn a_change_of_a_long_ordered_result_reads_a_bounded_number_of_rows() {
    let rows = 20 * VIEW_PAGE_ROWS;
    let store = store_with(rows);
    let text = "SELECT ?s ?o WHERE { ?s <urn:p> ?o } ORDER BY ?o";
    let mut c = circuit(&store, text, None);
    let reads = Rc::new(Cell::new(0));
    for i in [3, rows / 2, rows - 2] {
        let seen = reads.clone();
        seen.set(0);
        crate::ops::window::OUTPUT_SCAN_STEP
            .with(|h| *h.borrow_mut() = Some(Box::new(move || seen.set(seen.get() + 1))));
        run(
            &store,
            &mut c,
            &format!("DELETE DATA {{ <urn:s{i}> <urn:p> \"{i}\"^^<{XSD_INT}> }}"),
        )
        .unwrap();
        crate::ops::window::OUTPUT_SCAN_STEP.with(|h| *h.borrow_mut() = None);
        assert!(reads.get() <= 6 * VIEW_PAGE_ROWS, "read {}", reads.get());
        assert_eq!(table_rows(&version(&c).table), in_order(&c));
    }
}

#[test]
fn an_ordered_plan_keeps_new_rows_as_one_run() {
    // an empty window that gains ten pages of rows plans one run, which the scratch for
    // an empty table covers, and splits it into pages only as they are made
    let old = Arc::new(ViewTable::from_pages(1, Vec::new()));
    let mut planner = OrderedPlanner::new(&old);
    let rows = 10 * VIEW_PAGE_ROWS - 240;
    for i in 0..rows {
        planner.push(&[Id(i as u64)], 1);
    }
    let plan = planner.finish(&old);
    assert_eq!(plan.run_count(), 1);
    assert!(plan.runs_bytes() <= published::ordered_plan_scratch(0));
    let lens = plan.page_lens();
    assert_eq!(lens.len(), 10);
    assert_eq!(lens.iter().sum::<usize>(), rows);
    assert!(lens.iter().all(|&l| l == 1000));
    let table = plan.apply(
        |pos, f| {
            let _ = (pos as usize..rows).try_for_each(|i| f(&[Id(i as u64)], 1).then_some(()));
        },
        Arc::new,
    );
    assert_eq!(
        table.pages().iter().map(|p| p.len()).collect::<Vec<_>>(),
        lens
    );
    assert!(
        table
            .iter()
            .enumerate()
            .all(|(i, (r, _))| r == [Id(i as u64)])
    );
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

#[test]
fn a_pass_retried_after_a_refused_publication_evaluates_the_query_again() {
    // The refused insert is then deleted. The retry must rebuild from the
    // published frontier even when the subsequent net delta is empty.
    let text = "SELECT ?s ?o WHERE { ?s <urn:p> ?o }";
    for pooled in [false, true] {
        let store = store_with(ROWS);
        let pool = QueryPool::new(64 << 20);
        let published = pooled.then(|| Arc::new(AtomicU64::new(0)));
        let parsed = parse_query(text, None, &[]).unwrap();
        let mut c = Circuit::new(super::super::compile::compile(&parsed, None).unwrap(), None);
        c.set_pool(Some(pool.clone()), Some(pool.work_parent()));
        c.set_version_pool(published.clone()).unwrap();
        c.build(store.snapshot(), &Control::none()).unwrap();
        let v0 = version(&c);
        let applied = c.applied;
        let limit = Some(c.bytes() + 4096);
        c.max_memory_bytes = limit;
        c.set_local_limit(limit);
        let quad = format!("<urn:gone{pooled}> <urn:p> \"gone\" ");
        let res = run(&store, &mut c, &format!("INSERT DATA {{ {quad} }}"));
        assert!(
            matches!(&res, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory),
            "{:?}",
            res.map(|_| ())
        );
        assert!(Arc::ptr_eq(&version(&c), &v0));
        assert_eq!(c.applied, applied);
        assert_eq!(
            c.result.len(),
            v0.table.len(),
            "the refused pass left the committed result intact"
        );
        assert!(c.rebuild_pending);

        c.max_memory_bytes = None;
        c.set_local_limit(None);
        update::update(
            &store,
            &format!("DELETE DATA {{ {quad} }}"),
            &QueryOptions::default(),
        )
        .unwrap();
        let d = DeltaSet::read(&store, c.applied, &Control::none());
        assert!(d.complete && d.added.is_empty() && d.removed.is_empty());
        // a cancelled evaluation keeps the rebuild pending and the last version
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let res = c.advance(&d, &Control::with_cancel(cancel));
        assert!(
            matches!(res, Err(Error::Cancelled)),
            "{:?}",
            res.map(|_| ())
        );
        assert!(c.rebuild_pending && c.version_stale);
        assert!(Arc::ptr_eq(&version(&c), &v0));
        assert_eq!(c.applied, applied);
        // the changes since the restored commit are still empty, and the retry
        // evaluates the query again instead of skipping to an empty result
        let d = DeltaSet::read(&store, c.applied, &Control::none());
        assert!(d.complete && d.added.is_empty() && d.removed.is_empty());
        let advance = c.advance(&d, &Control::none()).unwrap();
        // compared with the last published version, which never held the refused row,
        // the evaluation changes nothing
        match advance {
            Advance::Reset(diff) => assert!(diff.is_empty(), "{} spurious changes", diff.len()),
            _ => panic!("the retry evaluates the query again"),
        }
        assert!(!c.rebuild_pending && !c.version_stale);
        let v1 = version(&c);
        assert_eq!(v1.commit, store.snapshot().commit);
        assert_eq!(v1.table.len(), ROWS);
        let gone = Some(oxrdf::Term::from(oxrdf::Literal::new_simple_literal(
            "gone",
        )));
        assert!(
            sorted_terms(&v1).iter().all(|(row, _)| row[1] != gone),
            "the deleted row is not published"
        );
        check_unordered(&c);
        check_fresh(&store, &c, text);
        // later passes apply their changes incrementally again
        run(
            &store,
            &mut c,
            &format!("INSERT DATA {{ <urn:next{pooled}> <urn:p> \"next\" }}"),
        )
        .unwrap();
        assert_eq!(copied(&v1.table, &version(&c).table), 1);
        check_unordered(&c);
        check_fresh(&store, &c, text);
        drop((v0, v1));
        drop(c);
        assert_eq!(pool.granted(), 0);
    }
}

#[test]
fn a_short_last_page_that_starts_alike_does_not_skip_the_pages_before_it() {
    // the first page and the one-row last page both start with the value 0, which the
    // hidden sort key tells apart
    let rows = 4 * VIEW_PAGE_ROWS + 1;
    let value = |i: usize| if i == 0 || i == rows - 1 { 0 } else { i };
    let store = store_of((0..rows).map(|i| (format!("s{i:05}"), value(i))));
    let text = "SELECT ?v WHERE { ?s <urn:p> ?v } ORDER BY ?s LIMIT 100000";
    let mut c = circuit(&store, text, None);
    assert!(c.ordered());
    let v0 = version(&c);
    let lens =
        |v: &ViewVersion| -> Vec<usize> { v.table.pages().iter().map(|p| p.len()).collect() };
    assert_eq!(
        lens(&v0),
        vec![
            VIEW_PAGE_ROWS,
            VIEW_PAGE_ROWS,
            VIEW_PAGE_ROWS,
            VIEW_PAGE_ROWS,
            1
        ]
    );
    // another 0 right after the first page
    let after = VIEW_PAGE_ROWS - 1;
    run(
        &store,
        &mut c,
        &format!("INSERT DATA {{ <urn:s{after:05}a> <urn:p> \"0\"^^<{XSD_INT}> }}"),
    )
    .unwrap();
    let v1 = version(&c);
    assert_eq!(
        lens(&v1),
        vec![
            VIEW_PAGE_ROWS,
            1,
            VIEW_PAGE_ROWS,
            VIEW_PAGE_ROWS,
            VIEW_PAGE_ROWS,
            1
        ]
    );
    for p in 0..v0.table.pages().len() {
        assert!(
            v1.table
                .pages()
                .iter()
                .any(|q| Arc::ptr_eq(&v0.table.pages()[p], q)),
            "page {p} is reused"
        );
    }
    assert_eq!(copied(&v0.table, &v1.table), 1);
    check_compared(&v0, &c);
    check_fresh(&store, &c, text);
}

#[test]
fn a_short_last_page_matched_ahead_of_a_changed_page_keeps_the_pages_after_it() {
    let rows = 4 * VIEW_PAGE_ROWS + 1;
    let store = store_of((0..rows).map(|i| (format!("s{i:05}"), i)));
    let text = "SELECT ?v WHERE { ?s <urn:p> ?v } ORDER BY ?s LIMIT 100000";
    let mut c = circuit(&store, text, None);
    assert!(c.ordered());
    let v0 = version(&c);
    let pages = v0.table.pages().len();
    assert_eq!(pages, 5);
    assert_eq!(v0.table.pages()[pages - 1].len(), 1);
    // A copy of the last page's row goes first, so the one-row last page matches
    // before page 0, and page 0 then differs at its third row.
    let tail = rows - 1;
    run(
        &store,
        &mut c,
        &format!(
            "INSERT DATA {{ <urn:a> <urn:p> \"{tail}\"^^<{XSD_INT}> }} ; \
             DELETE DATA {{ <urn:s00002> <urn:p> \"2\"^^<{XSD_INT}> }} ; \
             INSERT DATA {{ <urn:s00002> <urn:p> \"{}\"^^<{XSD_INT}> }}",
            10 * rows
        ),
    )
    .unwrap();
    let v1 = version(&c);
    assert_eq!(v1.table.len(), rows + 1);
    for p in 1..pages {
        assert!(
            v1.table
                .pages()
                .iter()
                .any(|q| Arc::ptr_eq(&v0.table.pages()[p], q)),
            "page {p} is reused"
        );
    }
    // the new first row and page 0 make two new pages
    assert_eq!(copied(&v0.table, &v1.table), 2);
    check_compared(&v0, &c);
    check_fresh(&store, &c, text);
}

#[test]
fn a_changed_first_row_keeps_the_pages_that_match_in_full() {
    // pages 0, 2, 4 and 6 start with the value 0 and differ from their second row on
    let pages = 8;
    let rows = pages * VIEW_PAGE_ROWS;
    let value = |i: usize| {
        if i.is_multiple_of(2 * VIEW_PAGE_ROWS) {
            0
        } else {
            i
        }
    };
    let store = store_of((0..rows).map(|i| (format!("s{i:05}"), value(i))));
    let text = "SELECT ?v WHERE { ?s <urn:p> ?v } ORDER BY ?s LIMIT 100000";
    let mut c = circuit(&store, text, None);
    assert!(c.ordered());
    let v0 = version(&c);
    assert_eq!(v0.table.pages().len(), pages);
    // the first row of page 0 changes, so the rows after page 1 start like page 0
    run(
        &store,
        &mut c,
        &format!(
            "DELETE DATA {{ <urn:s00000> <urn:p> \"0\"^^<{XSD_INT}> }} ; \
             INSERT DATA {{ <urn:s00000> <urn:p> \"{rows}\"^^<{XSD_INT}> }}"
        ),
    )
    .unwrap();
    let v1 = version(&c);
    assert_eq!(v1.table.len(), rows);
    for p in 1..pages {
        assert!(
            v1.table
                .pages()
                .iter()
                .any(|q| Arc::ptr_eq(&v0.table.pages()[p], q)),
            "page {p} is reused"
        );
    }
    assert_eq!(copied(&v0.table, &v1.table), 1);
    check_compared(&v0, &c);
    check_fresh(&store, &c, text);
}

#[test]
fn a_deletion_that_shrinks_the_index_fits_a_tight_budget() {
    // 1594 rows keep the index built for 8192, and 1593 cross the shrink threshold
    let rows = 8 * VIEW_PAGE_ROWS;
    let keep = 1594;
    let store = store_with(rows);
    let text = "SELECT ?s ?o WHERE { ?s <urn:p> ?o }";
    let pool = QueryPool::new(64 << 20);
    let parsed = parse_query(text, None, &[]).unwrap();
    let make = || {
        let mut c = Circuit::new(super::super::compile::compile(&parsed, None).unwrap(), None);
        c.set_pool(Some(pool.clone()), Some(pool.work_parent()));
        c.set_version_pool(None).unwrap();
        c.build(store.snapshot(), &Control::none()).unwrap();
        c
    };
    // an unbudgeted twin measures the pages the deletion copies
    let (mut c, mut twin) = (make(), make());
    let delete = |range: std::ops::Range<usize>| {
        let mut text_update = String::from("DELETE DATA { ");
        for i in range {
            text_update.push_str(&format!("<urn:s{i}> <urn:p> \"{i}\"^^<{XSD_INT}> . "));
        }
        text_update.push('}');
        update::update(&store, &text_update, &QueryOptions::default()).unwrap();
    };
    let advance = |c: &mut Circuit| {
        let d = DeltaSet::read(&store, c.applied, &Control::none());
        c.advance(&d, &Control::none()).map(|_| ())
    };
    let mut gone = 0;
    while gone < rows - keep {
        let n = (rows - keep - gone).min(VIEW_PAGE_ROWS);
        delete(gone..gone + n);
        advance(&mut c).unwrap();
        advance(&mut twin).unwrap();
        gone += n;
    }
    assert_eq!(version(&c).table.len(), keep);
    let (serial, bytes) = {
        let index = c.slots.as_ref().expect("an index");
        (index.serial, index.bytes())
    };
    assert!(SlotIndex::bytes_for(keep) * 4 >= bytes);
    assert!(SlotIndex::bytes_for(keep - 1) * 4 < bytes);
    delete(gone..gone + 1);
    let before = version(&twin);
    advance(&mut twin).unwrap();
    let after = version(&twin);
    let pages: u64 = after
        .table
        .pages()
        .iter()
        .filter(|p| !before.table.pages().iter().any(|q| Arc::ptr_eq(p, q)))
        .map(|p| ViewPage::bytes_for(2, p.len()))
        .sum();
    assert!(pages > 0);
    // room for the copied pages and the pass, not for a second index beside the first
    let slack = 6 << 10;
    assert!(SlotIndex::bytes_for(keep - 1) > slack);
    let limit = Some(c.bytes() + pages + slack);
    c.max_memory_bytes = limit;
    c.set_local_limit(limit);
    advance(&mut c).unwrap();
    assert_eq!(version(&c).table.len(), keep - 1);
    let index = c.slots.as_ref().expect("an index");
    assert_ne!(index.serial, serial, "the index was built again");
    assert_eq!(index.bytes(), SlotIndex::bytes_for(keep - 1));
    check_unordered(&c);
    check_fresh(&store, &c, text);
}

#[test]
fn an_index_grown_into_its_headroom_refills_when_its_rows_fit() {
    // an index built for 6144 rows holds 7168 entries
    let rows = 6 * VIEW_PAGE_ROWS;
    let grown = 7000;
    let store = store_with(rows);
    let text = "SELECT ?s ?o WHERE { ?s <urn:p> ?o }";
    let mut c = circuit(&store, text, None);
    let (serial, bytes, capacity) = {
        let index = c.slots.as_ref().expect("an index");
        (index.serial, index.bytes(), index.capacity)
    };
    assert_eq!(capacity, 7 * VIEW_PAGE_ROWS);
    let mut text_update = String::from("INSERT DATA { ");
    for i in rows..grown {
        text_update.push_str(&format!("<urn:s{i}> <urn:p> \"{i}\"^^<{XSD_INT}> . "));
    }
    text_update.push('}');
    run(&store, &mut c, &text_update).unwrap();
    assert_eq!(version(&c).table.len(), grown);
    assert_eq!(c.slots.as_ref().unwrap().serial, serial);
    // churn larger than the room left, in rows the cleared allocation holds
    let batch = 200;
    for pass in 0..4 {
        let mut text_update = String::from("DELETE DATA { ");
        for k in 0..batch {
            let i = pass * batch + k;
            text_update.push_str(&format!("<urn:s{i}> <urn:p> \"{i}\"^^<{XSD_INT}> . "));
        }
        text_update.push_str("} ; INSERT DATA { ");
        for k in 0..batch {
            text_update.push_str(&format!("<urn:r{pass}-{k}> <urn:p> <urn:o{k}> . "));
        }
        text_update.push('}');
        run(&store, &mut c, &text_update).unwrap();
        assert_eq!(version(&c).table.len(), grown);
        let index = c.slots.as_ref().expect("an index");
        assert_eq!(index.serial, serial, "pass {pass} built a new index");
        assert_eq!(index.bytes(), bytes);
        check_unordered(&c);
    }
    assert!(c.slots.as_ref().unwrap().refills >= 1);
    check_fresh(&store, &c, text);
}

struct HookGuard;

impl Drop for HookGuard {
    fn drop(&mut self) {
        CIRCUIT_TEST_HOOK.with(|slot| *slot.borrow_mut() = None);
    }
}

fn set_hook(cb: impl FnMut(CircuitTestPhase) + 'static) -> HookGuard {
    CIRCUIT_TEST_HOOK.with(|slot| *slot.borrow_mut() = Some(Box::new(cb)));
    HookGuard
}

/// The local limit of a circuit waiting for a rebuild, against which its charge is read.
const LIMIT: u64 = 1 << 30;

/// The bytes the circuit's budget charges locally.
fn charged(c: &Circuit) -> u64 {
    LIMIT - c.budget_handle().remaining_local().unwrap()
}

/// A view whose every row holds a computed literal of a few hundred bytes, which the
/// store does not hold and the circuit keeps as a local key.
fn padded_query() -> String {
    format!(
        "SELECT ?s (CONCAT(STR(?o), \"{}\") AS ?x) WHERE {{ ?s <urn:p> ?o }}",
        "x".repeat(256)
    )
}

/// A circuit whose last pass was refused, so its next pass evaluates the query again
/// and compares the result with the version it built.
fn pending_rebuild(store: &Store, text: &str, pool: Option<&Arc<QueryPool>>) -> Circuit {
    let parsed = parse_query(text, None, &[]).unwrap();
    let mut c = Circuit::new(super::super::compile::compile(&parsed, None).unwrap(), None);
    if let Some(pool) = pool {
        c.set_pool(Some(pool.clone()), Some(pool.work_parent()));
    }
    c.set_version_pool(None).unwrap();
    c.build(store.snapshot(), &Control::none()).unwrap();
    let limit = Some(c.bytes() + 4096);
    c.max_memory_bytes = limit;
    c.set_local_limit(limit);
    let res = run(
        store,
        &mut c,
        "INSERT DATA { <urn:refused> <urn:p> \"refused\" }",
    );
    assert!(
        matches!(&res, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory),
        "{:?}",
        res.map(|_| ())
    );
    assert!(c.rebuild_pending);
    c.max_memory_bytes = Some(LIMIT);
    c.set_local_limit(Some(LIMIT));
    c
}

#[test]
fn a_held_version_keeps_its_key_backings_charged_across_a_rebuild() {
    let store = store_with(4 * VIEW_PAGE_ROWS);
    let text = padded_query();
    let pool = QueryPool::new(256 << 20);
    let mut c = pending_rebuild(&store, &text, Some(&pool));
    let v0 = version(&c);
    let applied = c.applied;
    let keys = v0.terms.key_storage_bytes();
    assert!(keys > 4 * VIEW_PAGE_ROWS as u64 * 256);
    // the dictionary pays for the keys it shares with the version
    assert_eq!(c.version_bytes() + keys, v0.retained_bytes());

    // While the evaluation runs, the held version's charge includes its key backings,
    // whose dictionary the evaluation dropped.
    let handle = c.budget_handle();
    let held = Rc::new(Cell::new(None));
    let seen = held.clone();
    let guard = set_hook(move |phase| {
        if phase == CircuitTestPhase::AfterBuildSample && seen.get().is_none() {
            seen.set(Some(LIMIT - handle.remaining_local().unwrap()));
        }
    });
    let d = DeltaSet::read(&store, c.applied, &Control::none());
    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let res = c.advance(&d, &Control::with_cancel(cancel));
    assert!(
        matches!(res, Err(Error::Cancelled)),
        "{:?}",
        res.map(|_| ())
    );
    drop(guard);
    let held = held.get().expect("the evaluation started");
    assert!(
        held >= v0.retained_bytes(),
        "{held} bytes charged while the version holds {}",
        v0.retained_bytes()
    );

    // the restored version holds its keys alone, and they stay charged
    assert!(Arc::ptr_eq(&version(&c), &v0));
    assert_eq!(c.applied, applied);
    assert!(c.rebuild_pending && c.version_stale);
    assert_eq!(c.terms.key_count(), 0);
    assert_eq!(c.version_bytes(), v0.retained_bytes());
    assert_eq!(charged(&c), c.accounted_bytes());

    // the next rebuild holds the same charge, and its version shares a dictionary again
    let advance = c.advance(&d, &Control::none()).unwrap();
    match advance {
        Advance::Reset(diff) => assert_eq!(diff.len(), 1, "the refused row"),
        _ => panic!("the retry evaluates the query again"),
    }
    assert!(!c.rebuild_pending && !c.version_stale);
    let v1 = version(&c);
    assert_eq!(
        c.version_bytes() + v1.terms.key_storage_bytes(),
        v1.retained_bytes()
    );
    assert_eq!(charged(&c), c.accounted_bytes());
    check_unordered(&c);
    check_fresh(&store, &c, &text);
    drop((v0, v1));
    drop(c);
    assert_eq!(pool.granted(), 0);
}

#[test]
fn a_rebuild_admits_the_keys_its_comparison_adds() {
    let rows = 4 * VIEW_PAGE_ROWS;
    let store = store_with(rows);
    let text = padded_query();
    let mut c = pending_rebuild(&store, &text, None);
    let v0 = version(&c);
    let applied = c.applied;
    // every value changes, so the comparison adds every key of the version to the
    // dictionary of the new result
    update::update(
        &store,
        "DELETE { ?s <urn:p> ?o } INSERT { ?s <urn:p> ?n } \
         WHERE { ?s <urn:p> ?o FILTER(isNumeric(?o)) BIND(?o + 1000000 AS ?n) }",
        &QueryOptions::default(),
    )
    .unwrap();

    // Once the comparison starts, only a few dozen of the version's keys still fit.
    let handle = c.budget_handle();
    let hog: Rc<std::cell::RefCell<Option<crate::budget::ScratchLease>>> = Rc::default();
    let held = hog.clone();
    let guard = set_hook(move |phase| {
        if phase == CircuitTestPhase::CompareRows && held.borrow().is_none() {
            let remaining = handle.remaining_local().unwrap();
            let mut lease = crate::budget::ScratchLease::new(Some(handle.clone()));
            lease.try_reserve(remaining - (16 << 10)).unwrap();
            *held.borrow_mut() = Some(lease);
        }
    });
    let d = DeltaSet::read(&store, c.applied, &Control::none());
    assert!(d.complete);
    let res = c.advance(&d, &Control::none());
    assert!(
        matches!(&res, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory),
        "{:?}",
        res.map(|_| ())
    );
    drop(guard);
    assert!(hog.borrow_mut().take().is_some(), "the comparison started");

    // the rebuild's state and the keys the comparison added are discarded, and what
    // stays is charged
    assert!(Arc::ptr_eq(&version(&c), &v0));
    assert_eq!(c.applied, applied);
    assert!(c.rebuild_pending && c.version_stale);
    assert_eq!(c.terms.key_count(), 0);
    assert_eq!(c.result.len(), 0);
    assert_eq!(charged(&c), c.accounted_bytes());

    let advance = c.advance(&d, &Control::none()).unwrap();
    match advance {
        // every row of the version goes, and every row of the result, with the
        // refused row, comes
        Advance::Reset(diff) => assert_eq!(diff.len(), 2 * rows + 1),
        _ => panic!("the retry evaluates the query again"),
    }
    assert!(!c.rebuild_pending && !c.version_stale);
    assert_eq!(charged(&c), c.accounted_bytes());
    check_unordered(&c);
    check_fresh(&store, &c, &text);
}

#[test]
fn a_rebuild_cancelled_while_comparing_keeps_the_published_version() {
    let store = store_with(ROWS);
    let text = "SELECT ?s ?o WHERE { ?s <urn:p> ?o }";
    let mut c = pending_rebuild(&store, text, None);
    let v0 = version(&c);
    let applied = c.applied;
    // the cancellation arrives after the evaluation, in the middle of the comparison
    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let calls = Rc::new(Cell::new(0));
    let (flag, seen) = (cancel.clone(), calls.clone());
    let guard = set_hook(move |phase| {
        if phase == CircuitTestPhase::CompareRows {
            seen.set(seen.get() + 1);
            if seen.get() == 2 {
                flag.store(true, Ordering::SeqCst);
            }
        }
    });
    let d = DeltaSet::read(&store, c.applied, &Control::none());
    let res = c.advance(&d, &Control::with_cancel(cancel));
    assert!(
        matches!(res, Err(Error::Cancelled)),
        "{:?}",
        res.map(|_| ())
    );
    drop(guard);
    assert_eq!(calls.get(), 2);
    assert!(Arc::ptr_eq(&version(&c), &v0));
    assert_eq!(c.applied, applied);
    assert!(c.rebuild_pending && c.version_stale);
    assert_eq!(c.result.len(), 0);
    assert_eq!(charged(&c), c.accounted_bytes());

    let advance = c.advance(&d, &Control::none()).unwrap();
    match advance {
        Advance::Reset(diff) => assert_eq!(diff.len(), 1, "the refused row"),
        _ => panic!("the retry evaluates the query again"),
    }
    assert!(!c.rebuild_pending && !c.version_stale);
    assert_eq!(version(&c).commit, store.snapshot().commit);
    check_unordered(&c);
    check_fresh(&store, &c, text);
}

fn refuse_publication(store: &Store, c: &mut Circuit, change: &str) {
    c.set_local_limit(Some(LIMIT));
    let handle = c.budget_handle();
    let held = Rc::new(std::cell::RefCell::new(None));
    let hog = held.clone();
    let guard = set_hook(move |phase| {
        if phase == CircuitTestPhase::BeforeDeltaPublication {
            let mut lease = crate::budget::ScratchLease::new(Some(handle.clone()));
            lease
                .try_reserve(handle.remaining_local().unwrap())
                .unwrap();
            *hog.borrow_mut() = Some(lease);
        }
    });
    let result = run(store, c, change);
    drop(guard);
    assert!(held.borrow_mut().take().is_some());
    assert!(matches!(result, Err(Error::BudgetExceeded(_))));
}

#[test]
fn pending_window_reads_stay_on_the_last_publication_after_a_path_refill() {
    let store = Store::in_memory(StoreOptions::default());
    let triples = |n| {
        (0..n)
            .map(|i| format!("<urn:a> <urn:p> <urn:b{i:03}> . "))
            .collect::<String>()
    };
    update::update(
        &store,
        &format!("INSERT DATA {{ {} }}", triples(150)),
        &QueryOptions::default(),
    )
    .unwrap();
    let text = "SELECT ?x WHERE { <urn:a> <urn:p>+ ?x } ORDER BY ?x LIMIT 3";
    let mut c = circuit(&store, text, None);
    assert!(c.has_fixpoint() && c.ordered());
    let old = c.rows();
    assert_eq!(old.len(), 3);
    refuse_publication(
        &store,
        &mut c,
        &format!("DELETE DATA {{ {} }}", triples(110)),
    );
    assert!(c.rebuild_pending);
    assert!(c.root.result_window().unwrap().0.refills > 0);
    assert_eq!(old, c.rows());
    assert_eq!(old, c.rows_charged().unwrap().0);
    let (live, lease) = c.live_rows_budgeted().unwrap();
    assert_eq!(live.len(), old.len());
    for (i, (row, (terms, count))) in live.iter().zip(&old).enumerate() {
        assert_eq!(&row.terms, terms);
        assert_eq!(row.count, count.unsigned_abs());
        assert_eq!(row.position, Some(i as u64));
    }
    drop((live, lease));
    assert!(c.moves().is_none() && c.moves_live_budgeted().unwrap().is_none());
    assert_eq!(charged(&c), c.accounted_bytes());
    let d = DeltaSet::read(&store, c.applied, &Control::none());
    assert!(matches!(
        c.advance(&d, &Control::none()).unwrap(),
        Advance::Reset(_)
    ));
    assert_ne!(old, c.rows());
    check_fresh(&store, &c, text);
}

fn path(n: &Node) -> Option<&crate::ops::path::PathOp> {
    if let Op::Path(p) = &n.op {
        return Some(p);
    }
    n.children().into_iter().find_map(path)
}

#[test]
fn refusal_restores_closure_records_witnesses_and_committed_bag() {
    let text = "SELECT ?x WHERE { <urn:a> <urn:p>+ ?x }";
    for mode in [Provenance::None, Provenance::why(), Provenance::Lineage] {
        let store = Store::in_memory(StoreOptions::default());
        update::update(
            &store,
            "INSERT DATA {
            <urn:a> <urn:p> <urn:b>, <urn:c>, <urn:d> .
            <urn:b> <urn:p> <urn:c> . <urn:c> <urn:p> <urn:b> .
            <urn:d> <urn:p> <urn:e> . <urn:e> <urn:p> <urn:d> .
        }",
            &QueryOptions::default(),
        )
        .unwrap();
        let query = parse_query(text, None, &[]).unwrap();
        let mut c = Circuit::new(crate::compile(&query, None).unwrap(), None);
        let pool = QueryPool::new(2 * LIMIT);
        c.set_pool(Some(pool.clone()), Some(pool.work_parent()));
        c.set_provenance(mode).unwrap();
        c.build(store.snapshot(), &Control::none()).unwrap();
        let snapshot = store.snapshot();
        let old = version(&c);
        let bag = c.result.clone();
        let ann = c.ann.clone();
        let before = path(&c.root).unwrap().fixed.clone();
        let applied = c.applied;
        // Replace a direct proof with a two-hop proof, disconnect a cycle
        // and add a new endpoint in the same pass.
        refuse_publication(
            &store,
            &mut c,
            "DELETE DATA {
            <urn:a> <urn:p> <urn:c>, <urn:d>
        } ; INSERT DATA { <urn:c> <urn:p> <urn:f> }",
        );
        assert_eq!(c.applied, applied);
        assert!(Arc::ptr_eq(&old, &version(&c)));
        assert_eq!(bag, c.result);
        assert_eq!(*ann, *c.ann);
        assert_eq!(charged(&c), c.accounted_bytes());
        let after = &path(&c.root).unwrap().fixed;
        assert_eq!(before.len(), after.len());
        for (fact, rec) in before.facts() {
            assert_eq!(after.record(&fact), Some(rec));
            assert_eq!(before.annotation(&fact), after.annotation(&fact));
        }
        assert!(c.rebuild_pending && c.version_stale);
        assert!(matches!(c.encode(&snapshot), Err(Error::Corrupt(_))));
        let d = DeltaSet::read(&store, applied, &Control::none());
        let Advance::Reset(diff) = c.advance(&d, &Control::none()).unwrap() else {
            panic!("expected a rebuild")
        };
        assert_eq!(diff.len(), 3);
        assert_eq!(c.result.len(), 3);
        assert!(!c.rebuild_pending);
        check_unordered(&c);
        check_fresh(&store, &c, text);
        drop((old, c));
        assert_eq!(pool.granted(), 0);
    }
}

#[test]
fn cancelled_advance_with_an_incomplete_delta_preserves_the_comparison_baseline() {
    let store = store_with(5);
    let text = "SELECT ?s ?o WHERE { ?s <urn:p> ?o }";
    let mut c = circuit(&store, text, None);
    let old = version(&c);
    let applied = c.applied;
    update::update(
        &store,
        "INSERT DATA { <urn:new> <urn:p> 42 }",
        &QueryOptions::default(),
    )
    .unwrap();
    let mut d = DeltaSet::read(&store, applied, &Control::none());
    d.complete = false;
    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(true));
    assert!(matches!(
        c.advance(&d, &Control::with_cancel(cancel)),
        Err(Error::Cancelled)
    ));
    assert!(c.rebuild_pending && c.version_stale);
    assert!(Arc::ptr_eq(&version(&c), &old));
    assert_eq!(c.rows(), old.to_view_rows().rows);
    assert_eq!(c.applied, applied);
    assert!(c.encode(&d.snapshot).is_err());
    assert!(c.decode(&[], &d.snapshot).is_err());
    assert!(Arc::ptr_eq(&version(&c), &old));
    assert!(c.rebuild_pending && c.encode(&d.snapshot).is_err());
    let Advance::Reset(diff) = c.advance(&d, &Control::none()).unwrap() else {
        panic!("expected a rebuild")
    };
    assert_eq!(diff.len(), 1);
    check_fresh(&store, &c, text);
}

#[test]
fn refusing_a_delta_after_local_id_remap_restores_the_original_publication() {
    let store = store_with(3);
    let text = r#"SELECT ?s (CONCAT("local", STR(?o)) AS ?v) WHERE { ?s <urn:p> ?o }"#;
    let mut c = circuit(&store, text, None);
    assert!(c.terms.key_count() > 0);
    let old = version(&c);
    let applied = c.applied;
    refuse_publication(
        &store,
        &mut c,
        r#"INSERT DATA { <urn:new> <urn:p> "local0" }"#,
    );
    assert!(c.rebuild_pending && c.version_stale);
    assert!(Arc::ptr_eq(&old, &version(&c)));
    assert_eq!(c.applied, applied);
    assert_eq!(c.rows_charged().unwrap().0, old.to_view_rows().rows);
    assert_eq!(charged(&c), c.accounted_bytes());
    let d = DeltaSet::read(&store, applied, &Control::none());
    let Advance::Reset(diff) = c.advance(&d, &Control::none()).unwrap() else {
        panic!("expected a rebuild")
    };
    assert_eq!(diff.len(), 1);
    check_fresh(&store, &c, text);
}

#[test]
fn recovery_full_proof_table_replaces_in_place_before_refusal() {
    let store = Store::in_memory(StoreOptions::default());
    update::update(
        &store,
        "INSERT DATA { <urn:a> <urn:p> <urn:b>, <urn:c>, <urn:d> . <urn:b> <urn:p> <urn:c> }",
        &QueryOptions::default(),
    )
    .unwrap();
    let query = parse_query("SELECT ?x WHERE { <urn:a> <urn:p>+ ?x }", None, &[]).unwrap();
    let mut c = Circuit::new(crate::compile(&query, None).unwrap(), None);
    c.set_provenance(Provenance::why()).unwrap();
    c.build(store.snapshot(), &Control::none()).unwrap();
    let closure = &path(&c.root).unwrap().fixed;
    let storage = closure.annotation_storage();
    assert_eq!(closure.len(), storage.0);
    let proofs = closure
        .facts()
        .into_iter()
        .map(|(f, _)| (f, closure.annotation(&f).unwrap().clone()))
        .collect::<Vec<_>>();
    refuse_publication(&store, &mut c, "DELETE DATA { <urn:a> <urn:p> <urn:c> }");
    let closure = &path(&c.root).unwrap().fixed;
    for (fact, proof) in proofs {
        assert_eq!(closure.annotation(&fact), Some(&proof));
    }
    assert_eq!(closure.annotation_storage(), storage);
    assert_eq!(charged(&c), c.accounted_bytes());
}

#[test]
fn recovery_sparse_lineage_admits_one_original_per_projected_row() {
    let query = parse_query("SELECT ?s WHERE { ?s <urn:p> ?o }", None, &[]).unwrap();
    let mut c = Circuit::new(crate::compile(&query, None).unwrap(), None);
    let pool = QueryPool::new(16 << 20);
    c.set_pool(Some(pool.clone()), Some(pool.work_parent()));
    let mode = Provenance::Lineage;
    c.set_provenance(mode).unwrap();
    let row: Row = Box::new([Id(1)]);
    let atom = |i| prov::Atom::Fact(FactKey(prov::Key128::from_u128(i)));
    let mut sparse = prov::Ann::derivation(mode, (0..4096).map(atom).collect());
    let prov::Ann::Lineage(lineage) = &mut sparse else {
        unreachable!()
    };
    // The physical allocation survives deletion even when tombstones
    // reduce the reported insertion capacity.
    let capacity = lineage.atoms.capacity();
    lineage.atoms.retain(|k, _| *k == atom(0));
    assert!(capacity > 1024);
    c.ann.insert(row.clone(), sparse);
    let prov::Ann::Lineage(admitted) = &c.ann[&row] else {
        unreachable!()
    };
    assert_eq!(admitted.atoms.capacity(), capacity);
    let base = c.accounted_bytes();
    c.budget.try_set_state(base).unwrap();
    let changes = || {
        (1..=32)
            .map(|i| (row.clone(), 1, prov::Ann::derivation(mode, vec![atom(i)])))
            .collect::<AChanges>()
    };
    let mut log = prov::ResultUndo::new(c.scratch_lease());
    c.set_local_limit(Some(base + 2048));
    let input = changes();
    let largest = crate::test_alloc::record_largest(|| {
        assert!(matches!(
            c.absorb_budgeted(Some(input), Some(&mut log)),
            Err(Error::BudgetExceeded(_))
        ));
    });
    assert!(largest <= 2048, "allocated {largest} bytes before refusal");
    assert!(log.entries.is_empty());
    c.ann.finish_logged(log, false);
    c.budget.abort_pass(c.accounted_bytes());
    assert_eq!(c.accounted_bytes(), base);
    c.set_local_limit(Some(base + (1 << 20)));
    let mut log = prov::ResultUndo::new(c.scratch_lease());
    c.absorb_budgeted(Some(changes()), Some(&mut log)).unwrap();
    assert_eq!(log.entries.len(), 1);
    assert_eq!(c.ann[&row].count(), 33);
    // A second admission failure after the repeated changes must still
    // restore the one original, including its spare buckets.
    let remaining = c.budget_handle().remaining_local().unwrap();
    let mut held = c.scratch_lease();
    held.try_reserve(remaining).unwrap();
    let mut next = changes();
    next[0].0 = Box::new([Id(2)]);
    assert!(matches!(
        c.absorb_budgeted(Some(next), Some(&mut log)),
        Err(Error::BudgetExceeded(_))
    ));
    drop(held);
    log.cover_rollback(&c.budget_handle());
    c.ann.finish_logged(log, false);
    c.budget.abort_pass(c.accounted_bytes());
    let prov::Ann::Lineage(restored) = &c.ann[&row] else {
        unreachable!()
    };
    assert_eq!(restored.n, 1);
    assert_eq!(restored.atoms.len(), 1);
    assert_eq!(restored.atoms[&atom(0)], 1);
    assert_eq!(restored.atoms.capacity(), capacity);
    assert_eq!(c.accounted_bytes(), base);
    assert_eq!(c.budget_handle().remaining_local(), Some(1 << 20));
    drop(c);
    assert_eq!(pool.granted(), 0);
}

#[test]
fn recovery_cancelled_rebuild_preserves_why_and_resolves_old_facts() {
    let store = store_with(1);
    let query = parse_query(
        r#"SELECT (CONCAT("value", STR(?o)) AS ?v) WHERE { ?s <urn:p> ?o }"#,
        None,
        &[],
    )
    .unwrap();
    let mut c = Circuit::new(crate::compile(&query, None).unwrap(), None);
    c.set_provenance(Provenance::why()).unwrap();
    c.set_local_limit(Some(LIMIT));
    c.build(store.snapshot(), &Control::none()).unwrap();
    let before = c.annotated_rows();
    let annotation = before[0].2.clone().unwrap();
    let prov::Atom::Fact(key) = annotation.witnesses[0].atoms()[0] else {
        unreachable!()
    };
    let facts = c.resolve_facts(&[key], &Control::none()).unwrap();
    assert!(facts[0].1.is_some());
    let applied = c.applied;
    update::update(
        &store,
        "DELETE WHERE { ?s <urn:p> ?o }",
        &QueryOptions::default(),
    )
    .unwrap();
    let mut delta = DeltaSet::read(&store, applied, &Control::none());
    delta.complete = false;
    for _ in 0..2 {
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(true));
        assert!(matches!(
            c.advance(&delta, &Control::with_cancel(cancel)),
            Err(Error::Cancelled)
        ));
        assert_eq!(c.applied, applied);
        assert_eq!(c.rows(), vec![(before[0].0.clone(), 1)]);
        assert_eq!(c.annotated_rows(), before);
        let mut lease = c.scratch_lease();
        assert_eq!(
            c.annotated_rows_charged(&mut lease).unwrap(),
            vec![(before[0].0.clone(), 1, annotation.clone())]
        );
        drop(lease);
        assert_eq!(c.resolve_facts(&[key], &Control::none()).unwrap(), facts);
        assert_eq!(charged(&c), c.accounted_bytes());
        assert!(c.rebuild_pending && c.encode(&delta.snapshot).is_err());
    }
    c.advance(&delta, &Control::none()).unwrap();
    assert!(c.annotated_rows().is_empty());
    assert!(
        c.resolve_facts(&[key], &Control::none()).unwrap()[0]
            .1
            .is_none()
    );
}

fn lineage_fixture() -> (Circuit, Row) {
    let query = parse_query("SELECT ?s WHERE { ?s <urn:p> ?o }", None, &[]).unwrap();
    let mut c = Circuit::new(crate::compile(&query, None).unwrap(), None);
    c.set_provenance(Provenance::Lineage).unwrap();
    (c, Box::new([Id(1)]))
}

fn lineage_atom(i: u128) -> prov::Atom {
    prov::Atom::Fact(FactKey(prov::Key128::from_u128(i)))
}

#[test]
fn retained_compacted_lineage_growth_requires_the_overlapping_tables() {
    use sparkles_budget::sizes::table_bytes_for;
    let (mut c, row) = lineage_fixture();
    let mode = Provenance::Lineage;
    let mut original = prov::Ann::derivation(mode, (0..896).map(lineage_atom).collect());
    let prov::Ann::Lineage(l) = &mut original else {
        unreachable!()
    };
    assert_eq!(l.atoms.capacity(), 896);
    l.atoms.reserve(1);
    assert_eq!(l.atoms.capacity(), 1792);
    let backing = table_bytes_for::<(prov::Atom, i64)>(1792) as u64;
    c.ann.insert(row.clone(), original);
    let base = c.accounted_bytes();
    c.budget.try_set_state(base).unwrap();
    // This covers the journal and the compact copy but not its replacement.
    let limit = base + backing + 2048;
    c.set_local_limit(Some(limit));
    let mut log = prov::ResultUndo::new(c.scratch_lease());
    let delta = || {
        vec![(
            row.clone(),
            1,
            prov::Ann::derivation(mode, vec![lineage_atom(896)]),
        )]
    };
    let input = delta();
    let peak = crate::test_alloc::record_peak(|| {
        assert!(matches!(
            c.absorb_budgeted(Some(input), Some(&mut log)),
            Err(Error::BudgetExceeded(_))
        ));
    });
    assert!(peak <= limit - base);
    log.cover_rollback(&c.budget_handle());
    c.ann.finish_logged(log, false);
    c.budget.abort_pass(c.accounted_bytes());
    assert_eq!(c.accounted_bytes(), base);
    assert_eq!(c.budget_handle().remaining_local(), Some(limit - base));
    c.set_local_limit(Some(limit + backing));
    let mut log = prov::ResultUndo::new(c.scratch_lease());
    c.absorb_budgeted(Some(delta()), Some(&mut log)).unwrap();
    c.ann.finish_logged(log, true);
    c.budget.commit_pass(c.accounted_bytes()).unwrap();
    let prov::Ann::Lineage(after) = &c.ann[&row] else {
        unreachable!()
    };
    assert_eq!(after.atoms.len(), 897);
    assert_eq!(after.atoms.capacity(), 1792);
    assert_eq!(c.accounted_bytes(), base);
}

#[test]
fn retained_tombstones_do_not_release_lineage_backing() {
    use sparkles_budget::sizes::table_bytes_for;
    let (mut c, row) = lineage_fixture();
    let mode = Provenance::Lineage;
    let mut original = prov::Ann::derivation(mode, (0..1792).map(lineage_atom).collect());
    let prov::Ann::Lineage(l) = &mut original else {
        unreachable!()
    };
    let cap = l.atoms.capacity();
    l.atoms.retain(|k, _| *k == lineage_atom(0));
    assert!(
        l.atoms.capacity() <= cap / 2,
        "capacity after removals {}",
        l.atoms.capacity()
    );
    let backing = table_bytes_for::<(prov::Atom, i64)>(cap) as u64;
    c.ann.insert(row.clone(), original);
    let expected = c.ann.allocation_size() as u64 + 8 + size_of::<prov::Lineage>() as u64 + backing;
    assert_eq!(c.ann.result_bytes(1), expected);
    let base = c.accounted_bytes();
    c.budget.try_set_state(base).unwrap();
    c.set_local_limit(Some(base + backing - 1));
    let mut log = prov::ResultUndo::new(c.scratch_lease());
    let input = vec![(
        row.clone(),
        1,
        prov::Ann::derivation(mode, vec![lineage_atom(1)]),
    )];
    assert!(matches!(
        c.absorb_budgeted(Some(input), Some(&mut log)),
        Err(Error::BudgetExceeded(_))
    ));
    c.ann.finish_logged(log, false);
    c.budget.abort_pass(c.accounted_bytes());
    assert_eq!(c.budget_handle().remaining_local(), Some(backing - 1));
}

#[test]
fn retained_why_spare_slots_follow_the_held_version() {
    let store = store_with(1);
    let query = parse_query("SELECT ?s WHERE { ?s <urn:p> ?o }", None, &[]).unwrap();
    let mut c = Circuit::new(crate::compile(&query, None).unwrap(), None);
    let pool = QueryPool::new(16 << 20);
    c.set_pool(Some(pool.clone()), Some(pool.work_parent()));
    c.set_provenance(Provenance::why()).unwrap();
    c.build(store.snapshot(), &Control::none()).unwrap();
    let row = c.ann.keys().next().unwrap().clone();
    let mut a = c.ann.remove(&row).unwrap();
    let prov::Ann::Why(w) = &mut a else {
        unreachable!()
    };
    w.supports.reserve_exact(255);
    let spare = a.bytes_with_spare_supports() - a.bytes();
    assert!(spare > 4096);
    c.ann.insert(row, a);
    let cloned = c.ann.clone();
    assert_eq!(cloned.result_bytes(1), prov::map_bytes(&cloned, 1));
    drop(cloned);
    c.budget.try_set_state(c.accounted_bytes()).unwrap();
    let held = version(&c).retained_bytes() + prov::map_bytes(&c.ann, 1) + spare;
    let mut d = DeltaSet::read(&store, c.applied, &Control::none());
    d.complete = false;
    let limit = held + 1024;
    c.set_local_limit(Some(limit));
    let handle = c.budget_handle();
    let seen = Rc::new(Cell::new(None));
    let observed = seen.clone();
    let guard = set_hook(move |phase| {
        if phase == CircuitTestPhase::AfterBuildSample {
            observed.set(handle.remaining_local());
        }
    });
    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(true));
    assert!(matches!(
        c.advance(&d, &Control::with_cancel(cancel)),
        Err(Error::Cancelled)
    ));
    assert_eq!(seen.take(), Some(limit - held));
    assert_eq!(c.accounted_bytes(), held);
    assert_eq!(c.budget_handle().remaining_local(), Some(limit - held));
    c.set_local_limit(Some(held + 16384));
    assert!(matches!(
        c.advance(&d, &Control::none()).unwrap(),
        Advance::Reset(_)
    ));
    drop(guard);
    assert_eq!(seen.get(), Some(16384));
    assert!(!c.rebuild_pending);
    assert_eq!(
        c.budget_handle().remaining_local(),
        Some(held + 16384 - c.accounted_bytes())
    );
    assert!(c.accounted_bytes() < held);
    drop(c);
    assert_eq!(pool.granted(), 0);
}

#[test]
fn retained_lineage_deletions_keep_the_physical_charge_until_replacement() {
    use sparkles_budget::sizes::table_bytes_for;
    let (mut c, row) = lineage_fixture();
    let mode = Provenance::Lineage;
    let original = prov::Ann::derivation(mode, (0..1792).map(lineage_atom).collect());
    c.ann.insert(row.clone(), original);
    let base = c.accounted_bytes();
    c.budget.try_set_state(base).unwrap();
    c.set_local_limit(Some(base + (1 << 20)));
    let mut log = prov::ResultUndo::new(c.scratch_lease());
    let mut changes = Vec::new();
    // Split the removals across many changes to exercise accumulation
    // of tombstones even when each delta fits the current size class.
    for i in 1..1792 {
        let mut d = prov::Ann::derivation(mode, vec![lineage_atom(i)]).scaled(-1);
        let prov::Ann::Lineage(l) = &mut d else {
            unreachable!()
        };
        l.n = 0;
        changes.push((row.clone(), 0, d));
    }
    c.absorb_budgeted(Some(changes), Some(&mut log)).unwrap();
    let prov::Ann::Lineage(l) = &c.ann[&row] else {
        unreachable!()
    };
    assert_eq!(l.atoms.len(), 1);
    // Draining a clone reveals its physical capacity independently of
    // the remaining insertion headroom.
    let mut actual = l.atoms.clone();
    drop(actual.drain());
    let backing = table_bytes_for::<(prov::Atom, i64)>(actual.capacity()) as u64;
    assert_eq!(
        c.ann.result_bytes(1),
        c.ann.allocation_size() as u64 + 8 + size_of::<prov::Lineage>() as u64 + backing
    );
    log.cover_rollback(&c.budget_handle());
    c.ann.finish_logged(log, false);
    c.budget.abort_pass(c.accounted_bytes());
    assert_eq!(c.accounted_bytes(), base);
    assert_eq!(c.budget_handle().remaining_local(), Some(1 << 20));
}

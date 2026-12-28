use sparkles::sparql::{self, QueryOptions, pool::QueryPool};
use sparkles::{BoundedCursor, BudgetKind, CursorLimits, CursorStep, Dataset, Error};
use std::sync::Arc;

#[test]
fn detached_aliases_and_bytes_outlive_early_close_without_pinning_the_snapshot()
-> sparkles::Result<()> {
    let ds = Dataset::memory();
    let snap = ds.snapshot();
    let witness = Arc::downgrade(&snap);
    let pool = QueryPool::new(64 << 20);
    let text = "x".repeat(80_000);
    let q = format!("SELECT ?x (?x AS ?alias) ?unbound {{ VALUES ?x {{ \"{text}\" 2 3 }} }}");
    let opts = QueryOptions {
        pool: Some(pool.clone()),
        no_cache: true,
        ..Default::default()
    };
    let raw = sparql::select_cursor(snap, &q, &opts, &Default::default())?;
    let mut cursor = BoundedCursor::select(
        raw,
        CursorLimits {
            max_rows: 2,
            max_bytes: 300_000,
        },
    )?;
    let CursorStep::Item(row) = cursor.pull()? else {
        panic!()
    };
    assert!(row.charged_bytes() >= 2 * text.len() as u64);
    assert_eq!(row.as_ref()[0], row.as_ref()[1]);
    assert!(row.as_ref()[2].is_none());
    let CursorStep::Item(term) = cursor.detach_term(row.as_ref()[0].as_ref().unwrap())? else {
        panic!()
    };
    assert_eq!(term.as_ref(), row.as_ref()[0].as_ref().unwrap());
    assert!(matches!(
        cursor.detach_bytes(text.as_bytes())?,
        CursorStep::Full
    ));
    drop(term);
    let CursorStep::Item(frame) = cursor.detach_bytes(text.as_bytes())? else {
        panic!()
    };
    assert!(matches!(cursor.pull()?, CursorStep::Full));
    let clone = row.clone();
    drop(row);
    drop(ds);
    cursor.close();
    cursor.close();
    assert!(matches!(cursor.pull()?, CursorStep::End));
    assert!(witness.upgrade().is_none());
    let bytes = frame.charged_bytes() + clone.charged_bytes();
    assert_eq!(cursor.retained(), (2, bytes));
    assert!(pool.granted() >= bytes);
    assert_eq!(frame.as_ref(), text.as_bytes());
    drop(frame);
    assert_eq!(cursor.retained(), (1, clone.charged_bytes()));
    assert!(pool.granted() >= clone.charged_bytes());
    assert_eq!(
        clone.as_ref()[0].as_ref().unwrap().to_string(),
        format!("\"{text}\"")
    );
    drop(clone);
    assert_eq!(cursor.retained(), (0, 0));
    assert_eq!(pool.granted(), 0);
    Ok(())
}

#[test]
fn byte_window_resumes_without_losing_a_row_and_rejects_single_oversize_aliases()
-> sparkles::Result<()> {
    let ds = Dataset::memory();
    let text = "x".repeat(4096);
    let q = format!("SELECT ?x ?i {{ VALUES ?i {{ 1 2 3 }} BIND(\"{text}\" AS ?x) }} ORDER BY ?i");
    let limits = CursorLimits {
        max_rows: 10,
        max_bytes: 6000,
    };
    let mut cursor = BoundedCursor::select(ds.select_cursor(&q)?, limits)?;
    for i in 1..=3 {
        let page = cursor.collect_page()?;
        assert_eq!(page.len(), 1);
        assert_eq!(
            page[0].as_ref()[1],
            Some(sparkles::oxrdf::Literal::from(i).into())
        );
        if i != 3 {
            assert!(matches!(cursor.pull()?, CursorStep::Full));
        }
    }
    assert!(cursor.is_closed());
    let q = format!("SELECT ?x (?x AS ?alias) {{ BIND(\"{text}\" AS ?x) }}");
    let mut cursor = BoundedCursor::select(ds.select_cursor(&q)?, limits)?;
    assert!(
        matches!(cursor.pull(), Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::ResultBytes)
    );
    assert!(cursor.is_closed());
    assert_eq!(cursor.retained(), (0, 0));
    Ok(())
}

#[test]
fn graph_pages_retain_only_exported_quads() -> sparkles::Result<()> {
    let ds = Dataset::memory();
    let weak = Arc::downgrade(&ds.snapshot());
    let raw = ds.graph_cursor("CONSTRUCT { <urn:a> <urn:p> ?o } WHERE { VALUES ?o { 1 2 3 } }")?;
    let mut cursor = BoundedCursor::graph(
        raw,
        CursorLimits {
            max_rows: 1,
            max_bytes: 4096,
        },
    )?;
    let page = cursor.collect_page()?;
    assert_eq!(page.len(), 1);
    assert!(matches!(cursor.pull()?, CursorStep::Full));
    drop(page);
    let page = cursor.collect_page()?;
    cursor.close();
    drop(ds);
    assert!(weak.upgrade().is_none());
    assert_eq!(page[0].as_ref().predicate.as_str(), "urn:p");
    Ok(())
}

#[test]
fn byte_pressure_stops_before_pulling_even_at_eof() -> sparkles::Result<()> {
    let ds = Dataset::memory();
    let open = |max_bytes| {
        BoundedCursor::select(
            ds.select_cursor("SELECT ?s { VALUES ?s { <urn:first> } }")?,
            CursorLimits {
                max_rows: 4,
                max_bytes,
            },
        )
    };
    let charge = open(4096)?.collect_page()?[0].charged_bytes();
    for max_bytes in [charge, charge + 1] {
        let mut cursor = open(max_bytes)?;
        let page = cursor.collect_page()?;
        assert_eq!(page.len(), 1);
        assert!(matches!(cursor.pull()?, CursorStep::Full));
        drop(page);
        assert!(matches!(cursor.pull()?, CursorStep::End));
    }
    assert!(matches!(open(1)?.pull(), Err(Error::BudgetExceeded(_))));
    Ok(())
}

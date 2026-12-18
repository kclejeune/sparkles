use sparkles::oxrdf::{Literal, NamedNode, Variable};
use sparkles::{Dataset, Error, ExecutionMode, PreparedQuery, QueryExecution, QueryRequest};
use std::sync::{Arc, atomic::AtomicBool};

fn var(name: &str) -> Variable {
    Variable::new(name).unwrap()
}
fn iri(name: &str) -> NamedNode {
    NamedNode::new(name).unwrap()
}

#[test]
fn prepared_projection_and_bindings_are_isolated_across_branch_changes() -> sparkles::Result<()> {
    let root = Dataset::memory();
    root.create_branch("draft", &Default::default())?;
    let branch = root.branch("draft")?;
    branch.update("INSERT DATA { <urn:a> <urn:p> 1 . <urn:b> <urn:p> 2 }")?;
    let old = branch.read_snapshot();
    let prepared = branch.prepare("# SELECT * ?o ?phantom\n SELECT ?s ?missing ?o WHERE { ?s <urn:p> ?o . FILTER(?o = ?wanted) }")?;
    assert_eq!(prepared.metadata().variables, ["s", "missing", "o"]);
    assert!(!prepared.metadata().parameters.contains(&"phantom".into()));
    root.rename_branch("draft", "review")?;
    branch.update("DELETE WHERE { ?s ?p ?o }")?;
    root.create_branch("draft", &Default::default())?;
    for (value, name) in [(1, "urn:a"), (2, "urn:b"), (1, "urn:a")] {
        let request = QueryRequest::default()
            .bind(var("wanted"), Literal::from(3))
            .bind(var("wanted"), Literal::from(value));
        let result = prepared.query(&old, &request)?;
        assert_eq!(result.variables(), prepared.metadata().variables);
        assert_eq!(
            result.row(0)?.values(),
            &[
                Some(iri(name).into()),
                None,
                Some(Literal::from(value).into())
            ]
        );
        let QueryExecution::Select(mut cursor) = prepared.execute(
            &old,
            &request,
            &Default::default(),
            ExecutionMode::Streaming,
        )?
        else {
            panic!()
        };
        assert_eq!(cursor.variables(), result.variables());
        assert_eq!(
            cursor.next_batch()?.unwrap().row(0)?.values(),
            result.row(0)?.values()
        );
        assert!(
            prepared
                .query(&branch.read_snapshot(), &request)?
                .is_empty()
        );
        assert!(
            prepared
                .query(&root.branch("draft")?.read_snapshot(), &request)?
                .is_empty()
        );
    }
    assert!(matches!(
        prepared.query(
            &old,
            &QueryRequest::default().bind(var("phantom"), Literal::from(1))
        ),
        Err(Error::Invalid(_))
    ));
    Ok(())
}

#[test]
fn prepared_star_ignores_comments_iris_and_quoted_variables_and_keeps_duplicate_values()
-> sparkles::Result<()> {
    let ds = Dataset::memory();
    ds.update("INSERT DATA { <urn:s> <urn:p> <urn:t> }")?;
    let p = PreparedQuery::parse(
        "# ?a\n SELECT # ?a\n * { FILTER(\"?a\" != \"\") ?z ex:p ?a }",
        None,
        &[("ex".into(), "urn:".into())],
    )?;
    let read = ds.read_snapshot();
    let req = QueryRequest::default()
        .bind(var("z"), iri("urn:bad"))
        .bind_list(var("z"), vec![iri("urn:s").into(), iri("urn:s").into()]);
    assert_eq!(p.metadata().variables, ["z", "a"]);
    let result = p.query(&read, &req)?;
    assert_eq!(result.variables(), ["z", "a"]);
    assert_eq!(result.len(), 2);
    let QueryExecution::Select(mut cur) =
        p.execute(&read, &req, &Default::default(), ExecutionMode::Streaming)?
    else {
        panic!()
    };
    assert_eq!(cur.variables(), result.variables());
    assert_eq!(cur.next_batch()?.unwrap().len(), 2);
    assert_eq!(p.query(&read, &Default::default())?.len(), 1);
    let req = QueryRequest::default().cancel(Arc::new(AtomicBool::new(true)));
    assert!(matches!(p.query(&read, &req), Err(Error::Cancelled)));
    let req = QueryRequest::default().deadline(std::time::Instant::now());
    assert!(matches!(p.query(&read, &req), Err(Error::Timeout)));
    Ok(())
}

#[test]
fn prepared_graph_reuses_fixed_prefixes_for_scalar_bindings() -> sparkles::Result<()> {
    let ds = Dataset::memory();
    ds.update("INSERT DATA { <urn:a> <urn:p> 1 . <urn:b> <urn:p> 2 }")?;
    let p = PreparedQuery::parse(
        "CONSTRUCT { ?s ex:q ?o } WHERE { ?s ex:p ?o }",
        None,
        &[("ex".into(), "urn:".into())],
    )?;
    let r = p.query(
        &ds.read_snapshot(),
        &QueryRequest::default().bind(var("s"), iri("urn:b")),
    )?;
    assert_eq!(r.triples().len(), 1);
    assert_eq!(r.triples()[0].subject, iri("urn:b").into());
    Ok(())
}

#[test]
fn access_is_applied_on_every_execution_including_graph_reads() -> sparkles::Result<()> {
    use sparkles::access::{GraphAccess, Graphs};
    let ds = Dataset::memory();
    ds.update("INSERT DATA { <urn:s> <urn:p> 1 }")?;
    let read = ds.read_snapshot();
    let p = ds.prepare("SELECT ?s WHERE { ?s <urn:p> ?o }")?;
    let restricted = QueryRequest::default().graphs(Arc::new(GraphAccess::graphs(
        Graphs::none(),
        Graphs::none(),
    )));
    assert_eq!(p.query(&read, &Default::default())?.len(), 1);
    assert!(p.query(&read, &restricted)?.is_empty());
    assert_eq!(p.query(&read, &Default::default())?.len(), 1);
    ds.clear()?;
    let text = "CONSTRUCT WHERE { ?s <urn:p> ?o }";
    let mut cur = read.graph_cursor(text, &restricted, &Default::default())?;
    assert!(cur.next_batch()?.is_none());
    let mut cur = read.graph_cursor(text, &Default::default(), &Default::default())?;
    assert_eq!(cur.next_batch()?.unwrap().len(), 1);
    Ok(())
}

#[test]
fn list_parameters_never_expand_the_prepared_star_projection() -> sparkles::Result<()> {
    let ds = Dataset::memory();
    ds.update("INSERT DATA { <urn:a> <urn:p> 1 . <urn:b> <urn:p> 2 }")?;
    let read = ds.read_snapshot();
    for (modifier, expected) in [("", 2), ("DISTINCT", 1)] {
        let p = ds.prepare(&format!(
            "SELECT {modifier} * WHERE {{ ?s <urn:p> ?o FILTER(?o = ?wanted) }} ORDER BY ?s LIMIT 5"
        ))?;
        assert_eq!(p.metadata().variables, ["s", "o"]);
        for value in [1, 2, 1] {
            let v = Literal::from(value);
            let req = QueryRequest::default()
                .bind_list(var("wanted"), vec![v.clone().into(), v.clone().into()]);
            let answer = p.query(&read, &req)?;
            assert_eq!(answer.variables(), p.metadata().variables);
            assert_eq!(answer.len(), expected);
            assert_eq!(answer.row(0)?.values()[1], Some(v.into()));
            let QueryExecution::Select(mut cursor) =
                p.execute(&read, &req, &Default::default(), ExecutionMode::Streaming)?
            else {
                panic!()
            };
            assert_eq!(cursor.variables(), p.metadata().variables);
            let mut count = 0;
            while let Some(batch) = cursor.next_batch()? {
                assert_eq!(batch.row(0)?.values(), answer.row(0)?.values());
                count += batch.len();
            }
            assert_eq!(count, expected);
        }
    }
    // The parameter has two distinct values yet the outer solution is identical.
    for text in [
        "SELECT DISTINCT * WHERE { ?s <urn:p> ?o FILTER(?wanted > 0) } ORDER BY ?s LIMIT 2",
        "SELECT DISTINCT * WHERE { FILTER(?wanted > 0) }",
    ] {
        let p = ds.prepare(text)?;
        let req = QueryRequest::default().bind_list(
            var("wanted"),
            vec![Literal::from(1).into(), Literal::from(2).into()],
        );
        let answer = p.query(&read, &req)?;
        assert_eq!(answer.variables(), p.metadata().variables);
        assert_eq!(
            answer.len(),
            if answer.variables().is_empty() { 1 } else { 2 }
        );
        if !answer.variables().is_empty() {
            assert_ne!(answer.row(0)?.values(), answer.row(1)?.values());
        }
    }
    Ok(())
}

#[test]
fn guarded_dataset_queries_charge_the_view_and_release_it_with_the_result() -> sparkles::Result<()>
{
    use sparkles::access::{
        Decider, Exemptions, GraphAccess, Graphs, GuardDecision, GuardSnapshot, Preparation,
    };
    use sparkles::sparql::{QueryOptions, pool::QueryPool};
    struct Guard;
    impl GuardDecision for Guard {
        fn exempt(&self, _: &Arc<sparkles::store::Snapshot>) -> Vec<String> {
            panic!("bounded query called the legacy provider")
        }
        fn exempt_controlled(
            &self,
            _: &GuardSnapshot<'_>,
            prep: &Preparation,
        ) -> sparkles::Result<Exemptions> {
            let _temporary = prep.reserve(256 << 10)?;
            let mut output = Exemptions::new(prep)?;
            output.push("urn:allowed")?;
            Ok(output)
        }
    }
    let ds = Dataset::memory();
    ds.update("INSERT DATA { GRAPH <urn:allowed> { <urn:s> <urn:p> 1 } GRAPH <urn:other> { <urn:s> <urn:p> 2 } }")?;
    let pinned = ds.read_snapshot();
    let q = "SELECT ?g WHERE { GRAPH ?g { ?s <urn:p> ?o } }";
    let prepared = ds.prepare(q)?;
    let pool = QueryPool::new(32 << 20);
    let mut opts = QueryOptions {
        graphs: Some(Arc::new(GraphAccess::graphs(
            Graphs::All.guarded_by("urn:*", Decider(Arc::new(Guard))),
            Graphs::none(),
        ))),
        max_memory_bytes: Some(256 << 10),
        pool: Some(pool.clone()),
        ..Default::default()
    };
    let refused =
        |error| matches!(error, Error::BudgetExceeded(b) if b.kind == sparkles::BudgetKind::Memory);
    assert!(ds.query_with(q, &opts).is_err_and(refused));
    assert!(
        ds.select_cursor_with(q, &opts, &Default::default())
            .is_err_and(refused)
    );
    let request = QueryRequest::from_options(opts.clone());
    assert!(prepared.query(&pinned, &request).is_err_and(refused));
    assert_eq!(pool.granted(), 0);
    opts.max_memory_bytes = Some(8 << 20);
    let result = ds.query_with(q, &opts)?;
    assert_eq!(result.len(), 1);
    assert_eq!(result.row(0)?.values(), &[Some(iri("urn:allowed").into())]);
    assert!(pool.granted() > 0);
    drop(result);
    assert_eq!(pool.granted(), 0);
    let result = prepared.query(&pinned, &QueryRequest::from_options(opts))?;
    assert_eq!(result.len(), 1);
    assert_eq!(result.row(0)?.values(), &[Some(iri("urn:allowed").into())]);
    Ok(())
}

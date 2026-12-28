use sparkles::overview::{FacetsRequest, GroupsRequest};
use sparkles::oxrdf::NamedNode;
use sparkles::{Dataset, Error, QueryRequest, VectorQuery, VectorSearch};
use std::sync::{Arc, atomic::AtomicBool};

fn data() -> sparkles::Result<Dataset> {
    let ds = Dataset::memory();
    ds.update(
        r#"PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
    INSERT DATA {
        <urn:a> a <urn:T> ; rdfs:label "red fox" ; <urn:friend> <urn:b> ;
             <urn:v> "[1,0]"^^<urn:x-sparkles:vector> .
        <urn:b> a <urn:T> ; rdfs:label "blue bear" ;
             <urn:v> "[0,1]"^^<urn:x-sparkles:vector> .
        <urn:c> rdfs:label "red panda" .
        GRAPH <urn:g> { <urn:d> <urn:v> "[1,0]"^^<urn:x-sparkles:vector> }
    }"#,
    )?;
    Ok(ds)
}

fn vector() -> VectorSearch {
    VectorSearch::new(
        NamedNode::new("urn:v").unwrap(),
        VectorQuery::Coordinates(vec![1., 0.]),
        2,
    )
}

#[test]
fn vector_search_is_pinned_scoped_ranked_and_controlled() -> sparkles::Result<()> {
    let ds = data()?;
    let read = ds.read_snapshot();
    ds.clear()?;
    let mut search = vector();
    search.mode.exact = true;
    let request = QueryRequest::default();
    let answer = read.search_vector(&search, &request)?;
    assert_eq!(answer.commit, read.commit());
    assert_eq!(answer.hits.len(), 2);
    assert_eq!(answer.hits[0].subject.to_string(), "<urn:a>");
    assert_eq!(answer.hits[0].score, 1.);
    search.metric = Some(sparkles::vector::Metric::Euclidean);
    search.query = VectorQuery::Entity(NamedNode::new("urn:b").unwrap());
    assert_eq!(read.search_vector(&search, &request)?.hits[0].score, 0.);
    search = vector();
    search.graph = Some(NamedNode::new("urn:g").unwrap());
    let hits = read.search_vector(&search, &request)?.hits;
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].subject.to_string(), "<urn:d>");
    let cancelled = request.clone().cancel(Arc::new(AtomicBool::new(true)));
    assert!(matches!(
        read.search_vector(&search, &cancelled),
        Err(Error::Cancelled)
    ));
    search.query = VectorQuery::Coordinates(vec![f32::NAN]);
    assert!(read.search_vector(&search, &request).is_err());
    Ok(())
}

#[test]
fn graph_facets_and_plan_share_the_pinned_commit() -> sparkles::Result<()> {
    let ds = data()?;
    let read = ds.read_snapshot();
    let req = QueryRequest::default();
    let mut groups = GroupsRequest::from_json(&serde_json::json!({"within":{"class":"urn:T"}}))?;
    let facets = FacetsRequest::from_json(&serde_json::json!({
        "within":{"class":"urn:T"},"facets":[{"property":"urn:friend","kind":"values"}],"candidates":true
    }))?;
    assert_eq!(ds.graph().groups_typed(&groups, &req)?.members.len(), 2);
    assert_eq!(ds.graph().facets_typed(&facets, &req)?.size, 2);
    ds.clear()?;
    let graph = read.graph_report(&groups, &req)?;
    let bars = read.facets_report(&facets, &req)?;
    let plan = read.explain("SELECT ?s WHERE { ?s a <urn:T> }", &req)?;
    assert_eq!([graph.commit, bars.commit, plan.commit], [read.commit(); 3]);
    assert_eq!(graph.within.size, 2);
    assert!(
        graph
            .edges
            .iter()
            .any(|e| e.predicate.as_deref() == Some("urn:friend") && e.count == 1)
    );
    assert_eq!(bars.facets[0].values[0].value.to_string(), "<urn:b>");
    assert!(!plan.plan.operator.is_empty());
    groups.at = Some(sparkles::history::At::Head);
    assert!(read.graph_report(&groups, &req).is_err());
    Ok(())
}

#[cfg(feature = "text")]
#[test]
fn hybrid_preserves_optional_ranks_and_uses_the_pinned_text_index() -> sparkles::Result<()> {
    let ds = data()?;
    let index = ds.indexes().text();
    let work = index.prepare_enable(Default::default())?;
    assert!(index.status().is_none());
    work.run()?;
    let ctl = sparkles::task::Control {
        deadline: Some(std::time::Instant::now() + std::time::Duration::from_secs(5)),
        ..Default::default()
    };
    assert_eq!(index.wait_with(&ctl).state, sparkles::WaitState::Ready);
    let read = ds.read_snapshot();
    ds.update(r#"INSERT DATA { <urn:new> <http://www.w3.org/2000/01/rdf-schema#label> "red" }"#)?;
    let search = sparkles::HybridSearch {
        vector: vector(),
        text: "red".into(),
        predicates: vec![NamedNode::new("http://www.w3.org/2000/01/rdf-schema#label").unwrap()],
        text_limit: 10,
        limit: 10,
    };
    let hits = read.search_hybrid(&search, &Default::default())?.hits;
    assert_eq!(hits.len(), 3);
    assert_eq!(hits[0].subject.to_string(), "<urn:a>");
    assert!(
        hits.iter()
            .any(|h| h.text_rank.is_none() && h.vector_rank.is_some())
    );
    assert!(
        hits.iter()
            .any(|h| h.text_rank.is_some() && h.vector_rank.is_none())
    );
    let text = read.search_text(&sparkles::TextSearch {
        query: "red".into(),
        ..Default::default()
    })?;
    assert_eq!(text.hits.len(), 2);
    assert_eq!(text.commit, read.commit());
    Ok(())
}

#[cfg(feature = "ontology")]
#[test]
fn ontology_summary_does_not_follow_head() -> sparkles::Result<()> {
    let ds = Dataset::memory();
    ds.update("INSERT DATA { <urn:T> a <http://www.w3.org/2002/07/owl#Class> }")?;
    let read = ds.read_snapshot();
    ds.clear()?;
    let report = read.ontology_report(&Default::default(), &Default::default())?;
    assert_eq!(report.commit, read.commit());
    assert_eq!(report.summary.triples, 1);
    Ok(())
}

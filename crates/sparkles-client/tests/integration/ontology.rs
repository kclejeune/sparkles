use axum::Router;
use axum::extract::Request;
use axum::routing::get;
use serde_json::json;
use sparkles_client::ontology::{
    AllClasses, ClassifyRequest, DiffRequest, JustifyRequest, JustifyTarget, Mode, ModuleRequest,
    SearchRequest, Source,
};
use sparkles_client::{Client, DatasetType};
use tokio::net::TcpListener;

#[tokio::test]
async fn search_keeps_the_base_prefix_and_repeated_graphs() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = Client::new(format!("http://{}/prefix", server.local_addr().unwrap())).unwrap();
    let app = Router::new().fallback(get(|request: Request| async move {
        assert_eq!(request.uri().path(), "/prefix/api/v1/datasets/my%20ds%40review/ontology/search");
        assert_eq!(request.uri().query().unwrap(),
            "graph=default&graph=urn%3Ag&imports=false&mode=strict&q=A+%26+B&lang=fr%2Cen&fuzzy=false");
        axum::Json(json!({"dataset":"my ds","commit":2,"graphs":["default","urn:g"],
            "query":"A & B","results":[],"limit":10,"offset":0,"more":false,"next":null,"index":"built"}))
    }));
    let task = tokio::spawn(async move { axum::serve(server, app).await.unwrap() });
    let request = SearchRequest {
        source: Source {
            graph: vec!["default".into(), "urn:g".into()],
            imports: Some(false),
            mode: Some(Mode::Strict),
        },
        lang: vec!["fr".into(), "en".into()],
        fuzzy: Some(false),
        ..SearchRequest::new("A & B")
    };
    let page = client
        .ontology()
        .search("my ds@review", &request)
        .await
        .unwrap();
    assert_eq!(page.commit, 2);
    assert!(page.results.is_empty());
    task.abort();
}

#[test]
fn read_only_bodies_omit_unset_fields_and_select_exactly_one_target() {
    assert_eq!(
        serde_json::to_value(ClassifyRequest::default()).unwrap(),
        json!({})
    );
    let classify = ClassifyRequest {
        el_only: Some(true),
        assertions: Some(false),
        source: Source {
            graph: vec!["urn:graph".into()],
            ..Source::default()
        },
        ..ClassifyRequest::default()
    };
    assert_eq!(
        serde_json::to_value(classify).unwrap(),
        json!({"graph":["urn:graph"],"elOnly":true,"assertions":false})
    );
    assert_eq!(
        serde_json::to_value(JustifyRequest::new(JustifyTarget::Classes(AllClasses::All))).unwrap(),
        json!({"classes":"all"})
    );
    assert_eq!(
        serde_json::to_value(ModuleRequest::new(["urn:Cat"])).unwrap(),
        json!({"seed":["urn:Cat"]})
    );
}

// Run with SPARKLES_CLIENT_TEST_URL set to an isolated server with ontology and
// reasoning enabled. Each run creates and removes its own persistent dataset.
#[tokio::test]
#[ignore = "requires SPARKLES_CLIENT_TEST_URL"]
async fn live_ontology_reads_leave_the_head_unchanged() -> sparkles_client::Result<()> {
    let url = std::env::var("SPARKLES_CLIENT_TEST_URL").unwrap();
    let client = Client::new(&url)?;
    let name = format!("ontology-{}", uuid::Uuid::new_v4());
    let ds = client
        .create_dataset(&name, DatasetType::Persistent)
        .await?;
    let start = ds
        .update(
            r#"
        PREFIX owl: <http://www.w3.org/2002/07/owl#>
        PREFIX ex: <http://ex.org/>
        INSERT DATA { ex:Cat a owl:Class . ex:Dog a owl:Class . ex:CatDog a owl:Class . }
    "#,
        )
        .await?
        .commit_seq
        .unwrap();
    let head = ds
        .update(
            r#"
        PREFIX owl: <http://www.w3.org/2002/07/owl#>
        PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
        PREFIX ex: <http://ex.org/>
        INSERT DATA { ex:CatDog rdfs:subClassOf ex:Cat, ex:Dog . ex:Cat owl:disjointWith ex:Dog . }
    "#,
        )
        .await?
        .commit_seq
        .unwrap();
    let iri = "http://ex.org/CatDog";
    let search = SearchRequest::new("CatDog");
    let classify = ClassifyRequest {
        nodes: Some(true),
        ..ClassifyRequest::default()
    };
    let diff = DiffRequest::new(start);
    let mut justify = JustifyRequest::new(JustifyTarget::Class(iri.into()));
    justify.profile = Some("owl-rl".into());
    let module = ModuleRequest::new([iri]);
    let api = client.ontology();
    let page = api.search(&name, &search).await?;
    assert_eq!(page.results[0].iri, iri);
    let taxonomy = api.classify(&name, &classify).await?;
    assert!(taxonomy.unsatisfiable.iter().any(|c| c == iri));
    let changes = api.diff(&name, &diff).await?;
    assert_eq!((changes.from, changes.to), (start, head));
    assert!(
        changes
            .added
            .iter()
            .any(|axiom| axiom.r#type == "SubClassOf")
    );
    let support = api.justify(&name, &justify).await?;
    assert!(support.results[0].holds);
    assert_eq!(support.results[0].justifications[0].facts.len(), 3);
    let extracted = api.module(&name, &module).await?;
    assert!(extracted.signature.iter().any(|item| item == iri));

    #[cfg(feature = "blocking")]
    {
        let name = name.clone();
        tokio::task::spawn_blocking(move || -> sparkles_client::Result<()> {
            let client = sparkles_client::blocking::Client::new(url)?;
            let api = client.ontology();
            assert_eq!(api.search(&name, &search)?.results[0].iri, iri);
            assert_eq!(api.classify(&name, &classify)?.commit, i128::from(head));
            assert_eq!(api.diff(&name, &diff)?.added_count, changes.added_count);
            assert!(api.justify(&name, &justify)?.results[0].holds);
            assert_eq!(api.module(&name, &module)?.signature, extracted.signature);
            Ok(())
        })
        .await
        .unwrap()?;
    }
    assert_eq!(ds.commits(&Default::default()).await?.head, head);
    client.delete_dataset(&name).await
}

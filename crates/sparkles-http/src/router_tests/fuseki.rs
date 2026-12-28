//! Fuseki's admin routes and protocol details (`http/fuseki.rs`, `http/jena_formats.rs`):
//! dataset descriptions, offline datasets, `/$/stats`, `/$/backups-list`, the
//! validators, assembler bodies, Jena's binary syntaxes, `?graph=union`, direct naming
//! and `using-graph-uri`. The Jena client tests (`mise run test:jena-clients`) run Jena's
//! own clients against the same routes.

use super::*;
use crate::jena_formats::{JenaFormat, RdfWriter};

async fn call(app: &Router, method: &str, uri: &str, ct: Option<&str>, body: Vec<u8>) -> Resp {
    send_req(app, method, uri, ct, body).await
}

async fn get(app: &Router, uri: &str, accept: &str) -> Resp {
    get_accept(app, uri, Some(accept)).await
}

#[tokio::test]
async fn datasets_are_described_the_fuseki_way() {
    let s = server();
    let d = get(&s.app, "/$/datasets/ds", "*/*").await.json();
    assert_eq!(d["ds.name"], "/ds");
    assert_eq!(d["ds.state"], true);
    let services = d["ds.services"].as_array().unwrap();
    let query = services.iter().find(|s| s["srv.type"] == "query").unwrap();
    assert_eq!(
        query["srv.endpoints"],
        serde_json::json!(["", "sparql", "query"])
    );
    let server = get(&s.app, "/$/server", "*/*").await.json();
    assert!(server["uptime"].is_u64() && server["startDateTime"].is_string());
    assert_eq!(server["datasets"][0]["ds.name"], "/ds");
    let status = get(&s.app, "/$/status", "*/*").await.json();
    assert_eq!(status["datasets"], server["datasets"]);
    assert_eq!(status["startDateTime"], server["startDateTime"]);
    assert_eq!(
        call(&s.app, "POST", "/$/status", None, vec![]).await.status,
        StatusCode::METHOD_NOT_ALLOWED
    );
}

#[tokio::test]
async fn create_takes_name_and_type_beside_db_name_and_db_type() {
    let s = server();
    let json = Some("application/json");
    let r = call(
        &s.app,
        "POST",
        "/$/datasets",
        json,
        br#"{"name":"j1","type":"mem"}"#.to_vec(),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let r = call(
        &s.app,
        "POST",
        "/$/datasets?name=q1&type=mem",
        None,
        Vec::new(),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let form = Some("application/x-www-form-urlencoded");
    let r = call(
        &s.app,
        "POST",
        "/$/datasets",
        form,
        b"name=f1&dbType=mem".to_vec(),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    // each was created as the short field says, not as the `persistent` default
    for name in ["j1", "q1", "f1"] {
        let d = get(&s.app, &format!("/$/datasets/{name}"), "*/*").await;
        assert_eq!(d.status, StatusCode::OK, "{name}");
        assert_eq!(d.json()["type"], "mem", "{name}: {}", d.text());
    }
    // the same value under both spellings is accepted, different ones are not
    let r = call(
        &s.app,
        "POST",
        "/$/datasets",
        json,
        br#"{"name":"j2","dbName":"j2","type":"mem","dbType":"mem"}"#.to_vec(),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let r = call(
        &s.app,
        "POST",
        "/$/datasets",
        json,
        br#"{"name":"a","dbName":"b","dbType":"mem"}"#.to_vec(),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    assert!(
        r.text().contains("dbName 'b' and name 'a' differ"),
        "{}",
        r.text()
    );
    // disputed kinds, in a JSON body and in the query string, create nothing
    let r = call(
        &s.app,
        "POST",
        "/$/datasets",
        json,
        br#"{"name":"j3","dbType":"persistent","type":"mem"}"#.to_vec(),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    assert!(
        r.text()
            .contains("dbType 'persistent' and type 'mem' differ"),
        "{}",
        r.text()
    );
    let r = call(
        &s.app,
        "POST",
        "/$/datasets?name=q3&dbType=mem&type=tdb2",
        None,
        Vec::new(),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    for name in ["j3", "q3"] {
        let d = get(&s.app, &format!("/$/datasets/{name}"), "*/*").await;
        assert_eq!(d.status, StatusCode::NOT_FOUND, "{name}");
    }
    let r = call(
        &s.app,
        "POST",
        "/$/datasets",
        json,
        br#"{"dbType":"mem"}"#.to_vec(),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    assert!(r.text().contains("give dbName (or name)"), "{}", r.text());
}

#[tokio::test]
async fn an_offline_dataset_refuses_its_services() {
    let s = server();
    let ask = "/ds/sparql?query=ASK%7B%7D";
    let r = call(&s.app, "POST", "/$/datasets/ds?state=offline", None, vec![]).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(
        get(&s.app, ask, "*/*").await.status,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        get(&s.app, "/$/datasets/ds", "*/*").await.json()["ds.state"],
        false
    );
    // the admin routes still answer
    assert_eq!(
        get(&s.app, "/$/stats/ds", "*/*").await.status,
        StatusCode::OK
    );
    let r = call(&s.app, "POST", "/$/datasets/ds?state=active", None, vec![]).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(get(&s.app, ask, "*/*").await.status, StatusCode::OK);
    let r = call(&s.app, "POST", "/$/datasets/ds?state=asleep", None, vec![]).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let r = call(&s.app, "POST", "/$/datasets/ds", None, vec![]).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn stats_count_requests_per_dataset() {
    let s = server();
    get(&s.app, "/ds/sparql?query=ASK%7B%7D", "*/*").await;
    get(&s.app, "/ds/sparql?query=nonsense", "*/*").await;
    let all = get(&s.app, "/$/stats", "*/*").await.json();
    let ds = &all["datasets"]["/ds"];
    assert_eq!(ds["Requests"], 2, "{all}");
    assert_eq!(ds["RequestsGood"], 1);
    assert_eq!(ds["RequestsBad"], 1);
    assert_eq!(ds["endpoints"]["sparql"]["operation"], "query");
    let one = get(&s.app, "/$/stats/ds", "*/*").await.json();
    assert_eq!(one["datasets"]["/ds"]["Requests"], 2);
    assert!(one["quads"].is_u64(), "Sparkles' own members stay");
}

#[tokio::test]
async fn tasks_carry_fuseki_names_and_backups_are_listed() {
    let s = server();
    // JSON cannot turn a Fuseki dump into a repository backup.
    for path in ["/$/backup/ds", "/$/backups/ds"] {
        let other = server();
        let r = call(
            &other.app,
            "POST",
            path,
            Some("application/json"),
            br#"{"repository":"absent"}"#.to_vec(),
        )
        .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
        assert_eq!(
            get(&other.app, "/$/tasks", "*/*").await.json(),
            serde_json::json!([])
        );
        let r = call(&other.app, "POST", path, None, vec![]).await;
        assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
        let task = r.json();
        assert_eq!(task["task"], "Backup");
        super::tasks::wait_done(&other.state, task["id"].as_str().unwrap()).await;
    }
    let r = call(&s.app, "POST", "/$/backups/ds", None, vec![]).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    let t = r.json();
    assert_eq!(t["taskId"], t["id"]);
    assert_eq!(t["task"], "Backup");
    let id = t["id"].as_str().unwrap().to_string();
    let done = super::tasks::wait_done(&s.state, &id).await;
    assert_eq!(done.state, "done", "{:?}", done.message);
    let t = get(&s.app, &format!("/$/tasks/{id}"), "*/*").await.json();
    assert_eq!(t["success"], true);
    assert!(t["finished"].is_string());
    let list = get(&s.app, "/$/backups-list", "*/*").await.json();
    let files = list["backups"].as_array().unwrap();
    assert_eq!(files.len(), 1, "{list}");
    assert!(files[0].as_str().unwrap().starts_with("ds_"));
}

#[tokio::test]
async fn compaction_takes_delete_old() {
    let s = server();
    let r = call(&s.app, "POST", "/$/compact/ds?deleteOld=true", None, vec![]).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    super::tasks::wait_done(&s.state, r.json()["id"].as_str().unwrap()).await;
    let r = call(
        &s.app,
        "POST",
        "/$/compact/ds?deleteOld=false",
        None,
        vec![],
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn validators_answer_json_and_html() {
    let s = server();
    let j = "application/json";
    let ok = get(
        &s.app,
        "/$/validate/query?query=SELECT%20*%20%7B%3Fs%20%3Fp%20%3Fo%7D",
        j,
    )
    .await;
    let ok = ok.json();
    assert!(
        ok["formatted"].is_string() && ok["algebra"].is_string(),
        "{ok}"
    );
    let bad = get(&s.app, "/$/validate/query?query=SELECT%20*%20%7B", j)
        .await
        .json();
    assert_eq!(bad["errors"][0]["parse-error-line"], 1, "{bad}");
    let r = get(&s.app, "/$/validate/query", j).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let u = get(&s.app, "/$/validate/update?update=CLEAR%20ALL", j)
        .await
        .json();
    assert!(u["formatted"].is_string(), "{u}");
    let iri = get(
        &s.app,
        "/$/validate/iri?iri=http%3A%2F%2Fa%2Fb&iri=rel&iri=a%20b%3Ac&iri=HTTP%3A%2F%2Fa%3A80%2F",
        j,
    )
    .await
    .json();
    assert_eq!(iri["iris"][0]["errors"], serde_json::json!([]));
    assert_eq!(iri["iris"][0]["warning"], serde_json::json!([]));
    assert_eq!(iri["iris"][1]["warning"].as_array().unwrap().len(), 1);
    assert_eq!(iri["iris"][2]["errors"].as_array().unwrap().len(), 1);
    // the scheme and normalization warnings of `sparkles iri`
    let w = iri["iris"][3]["warning"].to_string();
    assert!(w.contains("scheme") && w.contains("port 80"), "{w}");
    let form = call(
        &s.app,
        "POST",
        "/$/validate/data",
        Some("application/x-www-form-urlencoded"),
        b"languageSyntax=Turtle&data=%3Ca%3E%20%3Cb%3E%20.".to_vec(),
    )
    .await;
    assert!(
        form.content_type.starts_with("text/html"),
        "{}",
        form.content_type
    );
    assert!(form.text().contains("parse-error"), "{}", form.text());
    let tag = get(&s.app, "/$/validate/langtag?langtag=en-us", j)
        .await
        .json();
    assert_eq!(tag["langtags"][0]["formatted"], "en-US");
}

#[tokio::test]
async fn datasets_from_assemblers() {
    let s = server();
    let cfg = r#"
        @prefix fuseki: <http://jena.apache.org/fuseki#> .
        @prefix ja: <http://jena.hpl.hp.com/2005/11/Assembler#> .
        [] a fuseki:Service ; fuseki:name "fromcfg" ;
           fuseki:endpoint [ fuseki:operation fuseki:query ; fuseki:name "sparql" ] ;
           fuseki:endpoint [ fuseki:operation fuseki:update ] ;
           fuseki:dataset [ a ja:MemoryDataset ] .
    "#;
    let r = call(
        &s.app,
        "POST",
        "/$/datasets",
        Some("text/turtle"),
        cfg.into(),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    assert_eq!(r.json()["type"], "mem");
    let bad = cfg
        .replace("ja:MemoryDataset", "ja:InfModel")
        .replace("fromcfg", "x");
    let r = call(
        &s.app,
        "POST",
        "/$/datasets",
        Some("text/turtle"),
        bad.into(),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(r.json()["error"].as_str().unwrap().contains("ja:InfModel"));
    // parameters come first, as in Fuseki
    let r = call(
        &s.app,
        "POST",
        "/$/datasets?dbName=params&dbType=mem",
        Some("text/turtle"),
        vec![],
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
}

/// A server without datasets whose service descriptions read files under `dir`.
fn with_load_dir(dir: &std::path::Path) -> Server {
    server_with(
        StoreOptions::default(),
        |st| st.file_loads = sparkles::sparql::FileLoads::under(dir).unwrap(),
        None,
    )
}

const CONFIG_PREFIXES: &str = r#"
    @prefix fuseki: <http://jena.apache.org/fuseki#> .
    @prefix ja: <http://jena.hpl.hp.com/2005/11/Assembler#> .
    @prefix text: <http://jena.apache.org/text#> .
    @prefix geosparql: <http://jena.apache.org/geosparql#> .
    @prefix tdb2: <http://jena.apache.org/2016/tdb#> .
"#;

/// A service description of `/NAME` with the dataset `dataset`.
fn description(name: &str, dataset: &str) -> Vec<u8> {
    format!(
        r#"{CONFIG_PREFIXES}
        [] a fuseki:Service ; fuseki:name "{name}" ;
           fuseki:endpoint [ fuseki:operation fuseki:query ] ;
           fuseki:endpoint [ fuseki:operation fuseki:update ] ;
           fuseki:dataset [ {dataset} ] ."#
    )
    .into_bytes()
}

async fn describe_dataset(s: &Server, query: &str, body: Vec<u8>) -> Resp {
    let uri = format!("/$/datasets{query}");
    call(&s.app, "POST", &uri, Some("text/turtle"), body).await
}

/// The task's record once it ended.
async fn ended(app: &Router, id: &str) -> serde_json::Value {
    for _ in 0..600 {
        let t = get(app, &format!("/$/tasks/{id}"), "*/*").await.json();
        if t["finished"].is_string() {
            return t;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("task {id} did not end");
}

async fn ask(app: &Router, ds: &str, query: &str) -> bool {
    let q = percent_encoding::utf8_percent_encode(query, percent_encoding::NON_ALPHANUMERIC);
    let r = get(
        app,
        &format!("/{ds}/sparql?query={q}"),
        "application/sparql-results+json",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    r.json()["boolean"].as_bool().unwrap()
}

#[tokio::test]
async fn an_assembler_loads_its_data_files_as_one_task() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("a.trig"),
        "<urn:a> <urn:p> 1 . <urn:g> { <urn:b> <urn:p> 2 }",
    )
    .unwrap();
    std::fs::write(dir.path().join("b.ttl"), "<urn:c> <urn:p> 3 .").unwrap();
    std::fs::write(dir.path().join("bad.ttl"), "<urn:c> <urn:p> .").unwrap();
    let s = with_load_dir(dir.path());
    let body = description(
        "data",
        "a ja:MemoryDataset ; ja:data <file:a.trig>, \"b.ttl\"",
    );

    // a dry run reports and creates nothing
    let r = describe_dataset(&s, "?dryRun=true", body.clone()).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert_eq!((&j["accepted"], &j["name"]), (&true.into(), &"data".into()));
    assert!(j["report"].as_array().unwrap().len() >= 2, "{j}");
    assert!(s.state.get("data").is_none());

    let req = Request::post("/$/datasets")
        .header(header::CONTENT_TYPE, "text/turtle")
        .body(Body::from(body))
        .unwrap();
    let (r, headers) = send_h(&s.app, req).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    assert_eq!(
        headers[header::LOCATION],
        format!("/$/tasks/{}", r.json()["taskId"].as_str().unwrap())
    );
    let t = ended(&s.app, r.json()["taskId"].as_str().unwrap()).await;
    assert_eq!(t["success"], true, "{t}");
    let ds = s.state.get("data").unwrap();
    assert_eq!(
        (ds.store.snapshot().len(), ds.store.head_commit().seq),
        (3, 1)
    );

    // one commit: a file that does not parse leaves none of them
    let body = description(
        "half",
        "a ja:MemoryDataset ; ja:data <file:a.trig>, <file:bad.ttl>",
    );
    let r = describe_dataset(&s, "", body).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    let t = ended(&s.app, r.json()["taskId"].as_str().unwrap()).await;
    assert_eq!(t["success"], false, "{t}");
    assert_eq!(s.state.get("half").unwrap().store.snapshot().len(), 0);
}

#[tokio::test]
async fn an_assembler_reads_files_of_the_load_directory_only() {
    let outer = tempfile::tempdir().unwrap();
    let dir = outer.path().join("load");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(outer.path().join("secret.ttl"), "<urn:a> <urn:p> 1 .").unwrap();
    let s = with_load_dir(&dir);
    for (dataset, status, what) in [
        ("ja:data <file:../secret.ttl>", 403, "load directory"),
        ("ja:data <file:../absent.ttl>", 403, "load directory"),
        ("ja:data <file:///etc/hostname>", 403, "load directory"),
        ("ja:data <file:absent.ttl>", 400, "no such file"),
    ] {
        let body = description("x", &format!("a ja:MemoryDataset ; {dataset}"));
        let r = describe_dataset(&s, "", body).await;
        assert_eq!(r.status.as_u16(), status, "{dataset}: {}", r.text());
        assert!(r.text().contains(what), "{dataset}: {}", r.text());
        assert!(s.state.get("x").is_none(), "{dataset}");
    }
    let rdfs =
        "a ja:DatasetRDFS ; ja:rdfsSchema <file:../secret.ttl> ; ja:dataset [ a ja:MemoryDataset ]";
    let r = describe_dataset(&s, "", description("x", rdfs)).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());

    // no --load-dir: no file at all
    let s = server();
    let body = description("x", "a ja:MemoryDataset ; ja:data <file:a.ttl>");
    let r = describe_dataset(&s, "", body).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    assert!(r.text().contains("--load-dir"), "{}", r.text());
}

#[cfg(feature = "text")]
#[tokio::test]
async fn an_assembler_enables_a_text_index_over_its_data() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("a.ttl"),
        "<urn:a> <http://www.w3.org/2000/01/rdf-schema#label> \"green parrot\" ; <urn:p> \"blue parrot\" .",
    )
    .unwrap();
    let s = with_load_dir(dir.path());
    let dataset = r#"a text:TextDataset ;
        text:dataset [ a ja:MemoryDataset ; ja:data <file:a.ttl> ] ;
        text:index [ a text:TextIndexLucene ; text:directory "mem" ;
            text:entityMap [ text:defaultField "label" ; text:entityField "uri" ;
                text:map ( [ text:field "label" ;
                    text:predicate <http://www.w3.org/2000/01/rdf-schema#label> ] ) ] ]"#;
    let r = describe_dataset(&s, "", description("txt", dataset)).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    let t = ended(&s.app, r.json()["taskId"].as_str().unwrap()).await;
    assert_eq!(t["success"], true, "{t}");
    let r = get(&s.app, "/api/v1/datasets/txt/search/text?q=parrot", "*/*").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert!(
        r.text().contains("green") && !r.text().contains("blue"),
        "{}",
        r.text()
    );
}

#[cfg(feature = "geo")]
#[tokio::test]
async fn an_assembler_enables_a_spatial_index_without_a_task() {
    let s = server();
    let dataset = r#"a geosparql:GeosparqlDataset ; geosparql:inference false ;
        geosparql:queryRewrite false ; geosparql:dataset [ a ja:MemoryDataset ]"#;
    let r = describe_dataset(&s, "", description("g", dataset)).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    assert!(r.json()["report"].is_array(), "{}", r.text());
    let geo = get(&s.app, "/api/v1/datasets/g/indexes/geo", "*/*")
        .await
        .json();
    assert_eq!(geo["enabled"], true, "{geo}");
    assert_eq!(geo["config"]["queryRewrite"], false, "{geo}");
}

#[tokio::test]
async fn an_assembler_sets_rdfs_on_read_and_aggregate_errors() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("schema.ttl"),
        "<urn:Dog> <http://www.w3.org/2000/01/rdf-schema#subClassOf> <urn:Animal> .",
    )
    .unwrap();
    std::fs::write(dir.path().join("a.ttl"), "<urn:rex> a <urn:Dog> .").unwrap();
    let s = with_load_dir(dir.path());
    let dataset = r#"a ja:DatasetRDFS ; ja:rdfsSchema <file:schema.ttl> ;
        ja:context [ ja:cxtName "sparkles:aggregateErrors" ; ja:cxtValue "spec" ] ;
        ja:dataset [ a ja:MemoryDataset ; ja:data <file:a.ttl> ]"#;
    let r = describe_dataset(&s, "", description("r", dataset)).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    ended(&s.app, r.json()["taskId"].as_str().unwrap()).await;
    assert!(ask(&s.app, "r", "ASK { <urn:rex> a <urn:Animal> }").await);
    assert_eq!(
        s.state.get("r").unwrap().store.aggregate_errors_setting(),
        Some(sparkles::sparql::AggregateErrors::Spec)
    );
}

#[cfg(feature = "reasoning")]
#[tokio::test]
async fn an_assembler_materializes_after_its_load() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("schema.ttl"),
        "<urn:Dog> <http://www.w3.org/2000/01/rdf-schema#subClassOf> <urn:Animal> .",
    )
    .unwrap();
    std::fs::write(dir.path().join("a.ttl"), "<urn:rex> a <urn:Dog> .").unwrap();
    std::fs::write(
        dir.path().join("r.rules"),
        "[r: (?x <urn:p> ?y) -> (?y <urn:q> ?x)]",
    )
    .unwrap();
    let s = with_load_dir(dir.path());
    let dataset = r#"a ja:RDFDataset ; ja:defaultGraph [ a ja:InfModel ;
        ja:baseModel [ a ja:MemoryModel ; ja:content [ ja:externalContent <file:a.ttl> ] ] ;
        ja:reasoner [ ja:reasonerURL <http://jena.hpl.hp.com/2003/RDFSExptRuleReasoner> ;
            ja:schema [ a ja:MemoryModel ; ja:content [ ja:externalContent <file:schema.ttl> ] ] ] ]"#;
    let r = describe_dataset(&s, "", description("inf", dataset)).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    let t = ended(&s.app, r.json()["taskId"].as_str().unwrap()).await;
    assert_eq!(t["success"], true, "{t}");
    let t = ended(&s.app, t["detail"]["reasonTask"].as_str().unwrap()).await;
    assert_eq!(t["success"], true, "{t}");
    assert!(ask(&s.app, "inf", "ASK { <urn:rex> a <urn:Animal> }").await);

    // backward rules are a query-time setting, with nothing to run
    let backward = r#"a ja:RDFDataset ; ja:defaultGraph [ a ja:InfModel ;
        <http://jena.hpl.hp.com/2003/RuleReasoner#ruleMode> "backward" ;
        ja:reasoner [ ja:reasonerURL <http://jena.hpl.hp.com/2003/GenericRuleReasoner> ;
            ja:rulesFrom <file:r.rules> ] ]"#;
    let r = describe_dataset(&s, "", description("back", backward)).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let setting = s.state.get("back").unwrap().dataset.query_reasoning();
    assert_eq!(setting.unwrap().default.as_deref(), Some("demand"));

    // rules that do not parse are refused before the dataset exists
    std::fs::write(dir.path().join("r.rules"), "[r: (?x").unwrap();
    let r = describe_dataset(&s, "", description("bad", backward)).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    assert!(s.state.get("bad").is_none());
}

#[tokio::test]
async fn a_dry_run_reports_a_refused_assembler() {
    let s = server();
    let body = description(
        "x",
        r#"a ja:MemoryDataset ; ja:context [ ja:cxtName "arq:queryTimeout" ; ja:cxtValue "1000" ]"#,
    );
    let r = describe_dataset(&s, "?dryRun=true", body.clone()).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert_eq!(j["accepted"], false);
    assert!(
        j["report"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["kind"] == "unsupported"),
        "{j}"
    );
    let r = describe_dataset(&s, "", body).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    // a form names no elements to report on, and must not create the dataset
    let r = call(
        &s.app,
        "POST",
        "/$/datasets?dbName=y&dbType=mem&dryRun=true",
        None,
        Vec::new(),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    assert!(s.state.get("y").is_none());
}

/// What a description names is checked in a dry run too, and a failed check is part of the
/// report. The request without `dryRun` keeps the status of the failure.
#[tokio::test]
async fn an_assembler_dry_run_reports_failed_preparation() {
    let outer = tempfile::tempdir().unwrap();
    let dir = outer.path().join("load");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("bad.rules"), "[r: (?x").unwrap();
    std::fs::write(dir.join("bad.ttl"), "<urn:a> <urn:p> .").unwrap();
    let s = with_load_dir(&dir);
    let mut cases = vec![
        (
            "a ja:MemoryDataset ; ja:data <file:absent.ttl>",
            400,
            "no such file",
        ),
        (
            "a ja:MemoryDataset ; ja:data <file:../absent.ttl>",
            403,
            "load directory",
        ),
        (
            "a ja:DatasetRDFS ; ja:rdfsSchema <file:bad.ttl> ; ja:dataset [ a ja:MemoryDataset ]",
            400,
            "bad.ttl",
        ),
    ];
    if cfg!(feature = "reasoning") {
        cases.push((
            r#"a ja:RDFDataset ; ja:defaultGraph [ a ja:InfModel ;
                <http://jena.hpl.hp.com/2003/RuleReasoner#ruleMode> "backward" ;
                ja:reasoner [ ja:reasonerURL <http://jena.hpl.hp.com/2003/GenericRuleReasoner> ;
                    ja:rulesFrom <file:bad.rules> ] ]"#,
            400,
            "the reasoner's rules",
        ));
    }
    for (dataset, status, what) in cases {
        let body = description("x", dataset);
        let r = describe_dataset(&s, "?dryRun=true", body.clone()).await;
        assert_eq!(r.status, StatusCode::OK, "{dataset}: {}", r.text());
        let j = r.json();
        assert_eq!(
            (&j["dryRun"], &j["accepted"]),
            (&true.into(), &false.into()),
            "{j}"
        );
        let items = j["report"].as_array().unwrap();
        assert!(
            items.iter().any(|i| i["kind"] == "unsupported"
                && i["place"] == "dataset /x"
                && i["message"].as_str().unwrap().contains(what)),
            "{dataset}: {j}"
        );
        let r = describe_dataset(&s, "", body).await;
        assert_eq!(r.status.as_u16(), status, "{dataset}: {}", r.text());
        assert!(r.text().contains(what), "{dataset}: {}", r.text());
        assert!(s.state.get("x").is_none(), "{dataset}");
    }
}

#[tokio::test]
async fn graph_store_takes_and_gives_jena_binary_syntaxes() {
    let s = server();
    let quad = oxrdf::Quad::new(
        oxrdf::NamedNode::new("http://example.org/x").unwrap(),
        oxrdf::NamedNode::new("http://example.org/p").unwrap(),
        oxrdf::Literal::new_simple_literal("thrift"),
        oxrdf::GraphName::DefaultGraph,
    );
    for (fmt, ct) in [
        (JenaFormat::Thrift, "application/rdf+thrift"),
        (JenaFormat::Protobuf, "application/rdf+protobuf"),
        (JenaFormat::RdfJson, "application/rdf+json"),
        (JenaFormat::TriX, "application/trix+xml"),
    ] {
        let mut w = RdfWriter::new(fmt, Vec::new());
        w.quad(&quad).unwrap();
        let body = w.finish().unwrap();
        let uri = "/ds/data?graph=http%3A%2F%2Fexample.org%2Fbin";
        let r = call(&s.app, "PUT", uri, Some(ct), body).await;
        assert_eq!(r.status, StatusCode::OK, "{ct}: {}", r.text());
        let nt = get(&s.app, uri, "application/n-triples").await.text();
        assert_eq!(
            nt.trim(),
            "<http://example.org/x> <http://example.org/p> \"thrift\" .",
            "{ct}"
        );
        let back = get(&s.app, uri, ct).await;
        assert_eq!(back.content_type, ct);
        let mut out = Vec::new();
        crate::jena_formats::transcode(fmt, &back.body[..], false, &mut out).unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), nt, "{ct}");
    }
    let r = call(
        &s.app,
        "PUT",
        "/ds/data?default",
        Some("application/rdf+thrift"),
        vec![1, 2, 3],
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
}

/// TriX in Graph Store requests, uploads, dataset exports and CONSTRUCT results: an
/// unnamed `<graph>` is the default graph, a named one a named graph.
#[tokio::test]
async fn trix_in_and_out() {
    let s = server();
    let doc = r#"<trix xmlns="http://www.w3.org/2004/03/trix/trix-1/">
  <graph>
    <triple><uri>urn:t:s</uri><uri>urn:t:p</uri><plainLiteral xml:lang="en">default</plainLiteral></triple>
  </graph>
  <graph>
    <uri>urn:t:g</uri>
    <triple><id>b</id><uri>urn:t:p</uri><typedLiteral datatype="http://www.w3.org/2001/XMLSchema#integer">5</typedLiteral></triple>
  </graph>
</trix>"#;
    // Jena's media type, on the dataset
    let r = call(
        &s.app,
        "POST",
        "/ds/data",
        Some("application/trix"),
        doc.into(),
    )
    .await;
    assert!(r.status.is_success(), "{}", r.text());
    let named = get(&s.app, "/ds/data?graph=urn:t:g", "application/n-triples").await;
    assert!(
        named.text().contains("<urn:t:p> \"5\"^^"),
        "{}",
        named.text()
    );
    let ask = "/ds/sparql?query=ASK%7B%3Curn%3At%3As%3E%20%3Fp%20%22default%22%40en%7D";
    assert_eq!(
        get(&s.app, ask, "application/json").await.json()["boolean"],
        true
    );

    // a named graph cannot go into one graph
    let r = call(
        &s.app,
        "PUT",
        "/ds/data?graph=urn:t:h",
        Some("application/trix+xml"),
        doc.into(),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());

    // the whole dataset as TriX holds the default graph and the named graphs
    let all = get(&s.app, "/ds/data", "application/trix").await;
    assert_eq!(all.status, StatusCode::OK);
    assert_eq!(all.content_type, "application/trix+xml");
    let mut nq = Vec::new();
    crate::jena_formats::transcode(JenaFormat::TriX, &all.body[..], true, &mut nq).unwrap();
    let nq = String::from_utf8(nq).unwrap();
    assert!(nq.contains("\"default\"@en ."), "{nq}");
    assert!(nq.contains("<urn:t:g> ."), "{nq}");

    // CONSTRUCT by content negotiation and by name
    let q = "CONSTRUCT%7B%3Fs%20%3Fp%20%3Fo%7DWHERE%7BGRAPH%20%3Curn%3At%3Ag%3E%7B%3Fs%20%3Fp%20%3Fo%7D%7D";
    for (uri, accept) in [
        (format!("/ds/sparql?query={q}"), "application/trix+xml"),
        (format!("/ds/sparql?query={q}&format=trix"), "*/*"),
    ] {
        let r = get(&s.app, &uri, accept).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        assert_eq!(r.content_type, "application/trix+xml", "{uri}");
        let mut nt = Vec::new();
        crate::jena_formats::transcode(JenaFormat::TriX, &r.body[..], false, &mut nt).unwrap();
        assert_eq!(String::from_utf8(nt).unwrap().lines().count(), 1, "{uri}");
    }

    // an upload by content type
    let r = call(
        &s.app,
        "POST",
        "/ds/upload",
        Some("application/trix+xml"),
        doc.replace("urn:t:", "urn:u:").into(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["count"], 2);
}

/// A Protobuf body of about 64 KiB whose 100 statements each use a 64 KiB prefix for
/// three terms, which is some 19 MiB of N-Quads.
fn expanding_protobuf() -> Vec<u8> {
    fn varint(mut v: usize, out: &mut Vec<u8>) {
        while v >= 0x80 {
            out.push((v & 0x7f) as u8 | 0x80);
            v >>= 7;
        }
        out.push(v as u8);
    }
    fn field(tag: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = vec![tag];
        varint(payload.len(), &mut out);
        out.extend_from_slice(payload);
        out
    }
    let iri = format!("http://ex.org/{}/", "x".repeat(64 << 10));
    let mut prefix = field(0x0a, b"p");
    prefix.extend(field(0x12, iri.as_bytes()));
    let mut body = Vec::new();
    let mut row = |row: Vec<u8>| {
        varint(row.len(), &mut body);
        body.extend(row);
    };
    row(field(0x0a, &prefix));
    let mut pname = field(0x0a, b"p");
    pname.extend(field(0x12, b"a"));
    let pname = field(0x22, &pname);
    let predicate = field(0x0a, &field(0x0a, b"http://ex.org/p"));
    let mut statement = field(0x0a, &pname);
    statement.extend(field(0x12, &predicate));
    statement.extend(field(0x1a, &pname));
    for _ in 0..100 {
        row(field(0x12, &statement));
    }
    body
}

/// The decompressed-size limit holds a Jena body by the quads it expands to as well as by
/// its own bytes, on the Graph Store routes and on uploads.
#[tokio::test]
async fn a_jena_body_that_expands_past_the_decompressed_limit_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let mut st =
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
    st.limits.max_decompressed_bytes = Some(1 << 20);
    let state = Arc::new(st);
    state.attach("ds", DbType::Mem, None).unwrap();
    let app = router(state.clone());
    let body = expanding_protobuf();
    assert!(body.len() < 80 << 10, "{}", body.len());
    for (method, uri) in [
        ("PUT", "/ds/data?default"),
        ("POST", "/ds/data?default"),
        ("POST", "/ds/data"),
        ("POST", "/ds/upload"),
        ("POST", "/ds/upload?graph=urn:t:g"),
    ] {
        let r = call(
            &app,
            method,
            uri,
            Some("application/rdf+protobuf"),
            body.clone(),
        )
        .await;
        assert_eq!(
            r.status,
            StatusCode::PAYLOAD_TOO_LARGE,
            "{method} {uri}: {}",
            r.text()
        );
    }
    assert_eq!(state.get("ds").unwrap().store.snapshot().len(), 0);
    // under the limit the same body loads
    let dir = tempfile::tempdir().unwrap();
    let mut st =
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
    st.limits.max_decompressed_bytes = Some(64 << 20);
    let state = Arc::new(st);
    state.attach("open", DbType::Mem, None).unwrap();
    let app = router(state);
    let r = call(
        &app,
        "POST",
        "/open/upload",
        Some("application/rdf+protobuf"),
        body,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
}

/// An upload aimed at one graph takes the triples of Jena's syntaxes and refuses a named
/// graph, as a write to a single graph does, whether the file is the body or a part of a
/// multipart form.
#[tokio::test]
async fn a_targeted_upload_refuses_a_named_graph_in_jena_syntaxes() {
    let s = server();
    let doc = r#"<trix xmlns="http://www.w3.org/2004/03/trix/trix-1/">
  <graph>
    <uri>urn:t:other</uri>
    <triple><uri>urn:t:s</uri><uri>urn:t:p</uri><plainLiteral>x</plainLiteral></triple>
  </graph>
</trix>"#;
    let r = call(
        &s.app,
        "POST",
        "/ds/upload?graph=urn:t:target",
        Some("application/trix+xml"),
        doc.into(),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    let r = send(
        &s.app,
        multipart(
            "/ds/upload?graph=urn:t:target",
            &[("file", Some("g.trix"), doc)],
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    // nothing reached either graph
    for g in ["urn:t:other", "urn:t:target"] {
        let r = get(
            &s.app,
            &format!("/ds/data?graph={g}"),
            "application/n-triples",
        )
        .await;
        assert!(!r.text().contains("urn:t:s"), "{g}: {}", r.text());
    }
    // without a target the named graph stays
    let r = send(
        &s.app,
        multipart("/ds/upload", &[("file", Some("g.trix"), doc)]),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = get(
        &s.app,
        "/ds/data?graph=urn:t:other",
        "application/n-triples",
    )
    .await;
    assert!(r.text().contains("urn:t:s"), "{}", r.text());
}

#[tokio::test]
async fn the_union_graph_is_read_only() {
    let s = server();
    let r = get(&s.app, "/ds/data?graph=union", "application/n-triples").await;
    assert_eq!(r.status, StatusCode::OK);
    // ex:dave's two triples in ex:g1; nothing of the default graph
    assert_eq!(r.text().lines().count(), 2, "{}", r.text());
    let r = call(
        &s.app,
        "PUT",
        "/ds/data?graph=union",
        Some("text/turtle"),
        vec![],
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn direct_naming_needs_the_flag() {
    let s = server();
    let r = get(&s.app, "/ds/graphs/one", "*/*").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);

    let dir = tempfile::tempdir().unwrap();
    let mut st =
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
    st.gsp_direct_naming = sparkles_runtime::state::GspDirectNaming::everywhere();
    let st = Arc::new(st);
    st.attach("ds", DbType::Mem, None).unwrap();
    let app = router(st);
    for suffix in [
        "%74ext/",
        "sparql%2Fdiff/",
        "live/ws/",
        "queries/a/",
        "mappings/m/run/",
    ] {
        let r = call(
            &app,
            "PUT",
            &format!("/ds/{suffix}"),
            Some("text/turtle"),
            b"<urn:s> <urn:p> <urn:o> .".to_vec(),
        )
        .await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{suffix}");
    }
    for suffix in [
        "ask",
        "changes",
        "check",
        "claims",
        "claims/dependents",
        "claims/identities",
        "claims/resolve",
        "claims/review",
        "claims/withdraw",
        "cypher",
        "diff",
        "explain",
        "facts",
        "geo",
        "graphql",
        "graphql/schema",
        "history",
        "live",
        "live/ws",
        "mappings/item/run",
        "memory/brief",
        "memory/episode",
        "memory/link",
        "memory/template",
        "memory/timeline",
        "queries/item",
        "recall",
        "shex",
        "sources",
        "sparql/diagnose",
        "sparql/diff",
        "sparql/explain",
        "temporal/select",
        "text",
    ] {
        let encoded = format!(
            "%{:02x}{}",
            suffix.as_bytes()[0],
            suffix[1..].replace('/', "%2F")
        );
        for path in [format!("/ds/{suffix}"), format!("/ds@main/{encoded}/")] {
            for method in ["GET", "POST", "PUT", "DELETE", "PATCH", "HEAD"] {
                let request = Request::builder()
                    .method(method)
                    .uri(&path)
                    .body(Body::empty())
                    .unwrap();
                assert_eq!(
                    send(&app, request).await.status,
                    StatusCode::NOT_FOUND,
                    "{method} {path}"
                );
            }
        }
    }
    for suffix in ["query/", "%71uery", "spa%72ql/"] {
        let r = get(
            &app,
            &format!("/ds/{suffix}?query=ASK%7B%7D"),
            "application/sparql-results+json",
        )
        .await;
        assert_eq!(r.status, StatusCode::OK, "{suffix}");
        assert_eq!(r.json()["boolean"], true);
    }
    let put = Request::put("/ds/graphs/one")
        .header(header::HOST, "localhost:5230")
        .header(header::CONTENT_TYPE, "text/turtle")
        .body(Body::from("<urn:s> <urn:p> <urn:o> ."))
        .unwrap();
    assert_eq!(send(&app, put).await.status, StatusCode::OK);
    let q = "/ds/sparql?query=ASK%7BGRAPH%20%3Chttp%3A%2F%2Flocalhost%3A5230%2Fds%2Fgraphs%2Fone%3E%7B%3Fs%20%3Fp%20%3Fo%7D%7D";
    let r = get(&app, q, "application/sparql-results+json").await.json();
    assert_eq!(r["boolean"], true, "{r}");
    let r = get(&app, "/ds/graphs/one?graph=x", "*/*").await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        get(&app, "/$/no/such/route", "*/*").await.status,
        StatusCode::NOT_FOUND
    );
}

/// A dataset with a read-only direct endpoint (`fuseki:gsp-direct-r`) takes no write at a
/// graph's own URL, and one that names none does not serve the URL at all.
#[tokio::test]
async fn read_only_direct_naming_refuses_writes() {
    let dir = tempfile::tempdir().unwrap();
    let mut st =
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
    st.gsp_direct_naming = sparkles_runtime::state::GspDirectNaming::parse(&[
        "ro=read".to_string(),
        "rw=read-write".to_string(),
    ])
    .unwrap();
    let st = Arc::new(st);
    for n in ["ro", "rw", "off"] {
        st.attach(n, DbType::Mem, None).unwrap();
    }
    let app = router(st);
    let ttl = |method: &str, ds: &str| {
        Request::builder()
            .method(method)
            .uri(format!("/{ds}/graphs/one"))
            .header(header::HOST, "localhost:5230")
            .header(header::CONTENT_TYPE, "text/turtle")
            .body(Body::from("<urn:s> <urn:p> <urn:o> ."))
            .unwrap()
    };
    // the read-write dataset takes a write and then serves it
    assert_eq!(send(&app, ttl("PUT", "rw")).await.status, StatusCode::OK);
    let read = |ds: &str| {
        Request::get(format!("/{ds}/graphs/one"))
            .header(header::HOST, "localhost:5230")
            .header(header::ACCEPT, "text/turtle")
            .body(Body::empty())
            .unwrap()
    };
    assert_eq!(send(&app, read("rw")).await.status, StatusCode::OK);
    // the read-only one refuses every kind of write with a 405 that lists what it allows
    for m in ["PUT", "POST", "DELETE", "PATCH"] {
        let res = app.clone().oneshot(ttl(m, "ro")).await.unwrap();
        assert_eq!(res.status(), StatusCode::METHOD_NOT_ALLOWED, "{m}");
        assert_eq!(
            res.headers().get(header::ALLOW).unwrap(),
            if m == "PATCH" {
                "GET,HEAD,POST,PUT,DELETE"
            } else {
                "GET, HEAD, OPTIONS"
            },
            "{m}"
        );
    }
    let ask = |ds: &str| {
        format!(
            "/{ds}/sparql?query=ASK%7BGRAPH%20%3Chttp%3A%2F%2Flocalhost%3A5230%2F{ds}%2Fgraphs%2Fone%3E%7B%3Fs%20%3Fp%20%3Fo%7D%7D"
        )
    };
    let r = get(&app, &ask("ro"), "application/sparql-results+json")
        .await
        .json();
    assert_eq!(r["boolean"], false, "nothing was written: {r}");
    // reads of the read-only dataset still work
    assert_ne!(
        send(&app, read("ro")).await.status,
        StatusCode::METHOD_NOT_ALLOWED
    );
    // a dataset that names no direct endpoint does not serve one
    assert_eq!(
        send(&app, ttl("PUT", "off")).await.status,
        StatusCode::NOT_FOUND
    );
    // each dataset's description lists the endpoint it has
    for (ds, want) in [("ro", "gsp-direct-r"), ("rw", "gsp-direct-rw")] {
        let d = get(&app, &format!("/$/datasets/{ds}"), "*/*").await.json();
        let kinds: Vec<&str> = d["ds.services"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["srv.type"].as_str().unwrap())
            .filter(|t| t.starts_with("gsp-direct"))
            .collect();
        assert_eq!(kinds, [want], "{ds}");
    }
    let d = get(&app, "/$/datasets/off", "*/*").await.json();
    assert!(
        d["ds.services"]
            .as_array()
            .unwrap()
            .iter()
            .all(|s| !s["srv.type"].as_str().unwrap().starts_with("gsp-direct"))
    );
}

#[tokio::test]
async fn updates_take_using_graph_uri() {
    let s = server();
    let form = "update=INSERT%20%7B%20GRAPH%20%3Curn%3Aout%3E%20%7B%20%3Fs%20%3Fp%20%3Fo%20%7D%20%7D%20WHERE%20%7B%20%3Fs%20%3Fp%20%3Fo%20%7D\
                &using-graph-uri=http%3A%2F%2Fexample.org%2Fg1";
    let r = call(
        &s.app,
        "POST",
        "/ds/update",
        Some("application/x-www-form-urlencoded"),
        form.into(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["inserted"], 2, "only ex:g1's two triples");
}

#[tokio::test]
async fn ask_in_csv_and_tsv_is_jenas_form() {
    let s = server();
    let csv = get(&s.app, "/ds/sparql?query=ASK%7B%7D", "text/csv")
        .await
        .text();
    assert_eq!(csv, "_askResult\r\ntrue\r\n");
    let tsv = get(
        &s.app,
        "/ds/sparql?query=ASK%7B%7D",
        "text/tab-separated-values",
    )
    .await
    .text();
    assert_eq!(tsv, "?_askResult\ntrue\n");
}

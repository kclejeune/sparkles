//! Mappings over HTTP (spec F19 §2.2 and §2.3): stored mappings, their runs in add and
//! replace mode, R2RML, RML and YARRRML mappings in uploads, CSVW standard mode and key
//! checks, template lookups, CSV bodies in the Graph Store protocol, and the
//! `connections` settings kind.

use super::{multipart, req, select_rows, send, server};
use axum::http::{StatusCode, header};

const PEOPLE: &str = "id,name,city\n1,Ann,b\n2,Bo,p\n";
const CITIES: &str = "id,label\nb,Berlin\np,Paris\n";

const YARRRML: &str = r#"prefixes:
  ex: http://ex.org/
mappings:
  person:
    sources:
      - [people.csv~csv]
    s: ex:person/$(id)
    graphs: ex:g
    po:
      - [ex:name, $(name)]
      - p: ex:city
        o:
          mapping: city
          condition:
            function: equal
            parameters:
              - [str1, $(city)]
              - [str2, $(id)]
  city:
    sources:
      - [cities.csv~csv]
    s: ex:city/$(id)
    graphs: ex:g
    po:
      - [ex:label, $(label)]
"#;

/// A mapping of one CSV file into the default graph.
const ONE_TABLE: &str = r#"prefixes:
  ex: http://ex.org/
mappings:
  person:
    sources:
      - [people.csv~csv]
    s: ex:person/$(id)
    po:
      - [ex:name, $(name)]
"#;

async fn count_graph(app: &axum::Router, g: &str) -> usize {
    select_rows(app, &format!("SELECT * {{ GRAPH <{g}> {{ ?s ?p ?o }} }}")).await
}

#[tokio::test]
async fn stored_mappings_are_versioned_and_run() {
    let s = server();
    // the kind comes from the media type
    let r = send(
        &s.app,
        req(
            "PUT",
            "/api/v1/datasets/ds/mappings/people?description=People",
            Some("text/plain"),
            YARRRML,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNSUPPORTED_MEDIA_TYPE, "{}", r.text());
    let r = send(
        &s.app,
        req(
            "PUT",
            "/api/v1/datasets/ds/mappings/people",
            Some("application/yaml"),
            "mappings: [nope",
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    let r = send(
        &s.app,
        req(
            "PUT",
            "/api/v1/datasets/ds/mappings/people?description=People",
            Some("application/yaml"),
            YARRRML,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let j = r.json();
    assert_eq!(j["kind"], "yarrrml");
    assert_eq!(
        j["summary"]["files"],
        serde_json::json!(["people.csv", "cities.csv"])
    );
    assert_eq!(
        j["summary"]["graphs"],
        serde_json::json!(["http://ex.org/g"])
    );
    // a stale If-Match is refused
    let mut put = req(
        "PUT",
        "/api/v1/datasets/ds/mappings/people",
        Some("application/yaml"),
        ONE_TABLE,
    );
    put.headers_mut()
        .insert(header::IF_MATCH, "\"v7\"".parse().unwrap());
    assert_eq!(
        send(&s.app, put).await.status,
        StatusCode::PRECONDITION_FAILED
    );

    let r = send(&s.app, req("GET", "/api/v1/datasets/ds/mappings", None, "")).await;
    let j = r.json();
    assert_eq!(j["mappings"][0]["name"], "people");
    assert!(j["mappings"][0].get("text").is_none());
    let r = send(
        &s.app,
        req("GET", "/api/v1/datasets/ds/mappings/people", None, ""),
    )
    .await;
    assert_eq!(r.json()["text"], YARRRML);
    let mut get = req("GET", "/api/v1/datasets/ds/mappings/people", None, "");
    get.headers_mut()
        .insert(header::ACCEPT, "application/yaml".parse().unwrap());
    assert_eq!(send(&s.app, get).await.text(), YARRRML);

    // a run without its files names the one it misses
    let r = send(
        &s.app,
        req("POST", "/api/v1/datasets/ds/mappings/people/run", None, ""),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    assert_eq!(r.json()["code"], "mapping-source-missing");
    // a dry run commits nothing
    let parts = [
        ("file", Some("people.csv"), PEOPLE),
        ("file", Some("cities.csv"), CITIES),
    ];
    let r = send(
        &s.app,
        multipart(
            "/api/v1/datasets/ds/mappings/people/run?dryRun=true",
            &parts,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(count_graph(&s.app, "http://ex.org/g").await, 0);
    let r = send(
        &s.app,
        multipart("/api/v1/datasets/ds/mappings/people/run", &parts),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert_eq!(j["quads"], 6);
    assert_eq!(j["version"], 1);
    assert_eq!(count_graph(&s.app, "http://ex.org/g").await, 6);
    let r = send(
        &s.app,
        req("GET", "/api/v1/datasets/ds/mappings/people", None, ""),
    )
    .await;
    assert_eq!(r.json()["lastRun"]["quads"], 6);
    assert_eq!(r.json()["lastRun"]["mode"], "add");

    // replace mode removes what the files no longer hold, and leaves other graphs
    let before = select_rows(&s.app, "SELECT * { ?s ?p ?o }").await;
    let fewer = [
        ("file", Some("people.csv"), "id,name,city\n1,Ann,b\n"),
        ("file", Some("cities.csv"), CITIES),
    ];
    let r = send(
        &s.app,
        multipart(
            "/api/v1/datasets/ds/mappings/people/run?mode=replace",
            &fewer,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(count_graph(&s.app, "http://ex.org/g").await, 4);
    assert_eq!(select_rows(&s.app, "SELECT * { ?s ?p ?o }").await, before);
    // a file the mapping does not read is refused
    let extra = [
        ("file", Some("people.csv"), PEOPLE),
        ("file", Some("cities.csv"), CITIES),
        ("file", Some("other.ttl"), "<http://e/s> <http://e/p> 1 ."),
    ];
    let r = send(
        &s.app,
        multipart("/api/v1/datasets/ds/mappings/people/run", &extra),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    assert!(r.text().contains("other.ttl"), "{}", r.text());

    // a template graph map cannot be replaced
    let templated = ONE_TABLE.replace(
        "    s: ex:person/$(id)\n",
        "    s: ex:person/$(id)\n    graphs: ex:g/$(id)\n",
    );
    let r = send(
        &s.app,
        req(
            "PUT",
            "/api/v1/datasets/ds/mappings/tg",
            Some("application/yaml"),
            &templated,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let r = send(
        &s.app,
        multipart(
            "/api/v1/datasets/ds/mappings/tg/run?mode=replace",
            &[("file", Some("people.csv"), PEOPLE)],
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());

    let r = send(
        &s.app,
        req(
            "GET",
            "/api/v1/datasets/ds/mappings/people/versions",
            None,
            "",
        ),
    )
    .await;
    assert_eq!(r.json()["versions"].as_array().unwrap().len(), 1);
    let r = send(
        &s.app,
        req("DELETE", "/api/v1/datasets/ds/mappings/people", None, ""),
    )
    .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let r = send(
        &s.app,
        req("GET", "/api/v1/datasets/ds/mappings/people", None, ""),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn uploads_take_rml_and_yarrrml_mappings() {
    let s = server();
    let r = send(
        &s.app,
        multipart(
            "/ds/upload",
            &[
                ("mapping", None, YARRRML),
                ("file", Some("people.csv"), PEOPLE),
                ("file", Some("cities.csv"), CITIES),
                ("file", Some("more.ttl"), "<http://e/s> <http://e/p> 1 ."),
            ],
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["tables"][0]["quads"], 6);
    assert_eq!(count_graph(&s.app, "http://ex.org/g").await, 6);
    assert_eq!(
        select_rows(&s.app, "SELECT * { <http://e/s> <http://e/p> 1 }").await,
        1
    );
    // a source without its part
    let r = send(
        &s.app,
        multipart(
            "/ds/upload",
            &[
                ("mapping", None, YARRRML),
                ("file", Some("people.csv"), PEOPLE),
            ],
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    assert_eq!(r.json()["code"], "mapping-source-missing");
    // a stored mapping by name
    let r = send(
        &s.app,
        req(
            "PUT",
            "/api/v1/datasets/ds/mappings/one",
            Some("application/yaml"),
            ONE_TABLE,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let r = send(
        &s.app,
        multipart(
            "/ds/upload?mapping=one",
            &[("file", Some("people.csv"), PEOPLE)],
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["tables"][0]["mapping"]["name"], "one");
    assert_eq!(
        select_rows(
            &s.app,
            "SELECT * { <http://ex.org/person/2> <http://ex.org/name> \"Bo\" }"
        )
        .await,
        1
    );
    let r = send(
        &s.app,
        multipart(
            "/ds/upload?mapping=nope",
            &[("file", Some("people.csv"), PEOPLE)],
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
}

const META: &str = r#"{"@context": "http://www.w3.org/ns/csvw", "tables": [
    {"url": "customer.csv", "tableSchema": {"primaryKey": "id",
      "aboutUrl": "http://ex.org/c/{id}",
      "columns": [{"name": "id"}, {"name": "name"}]}},
    {"url": "orders.csv", "tableSchema": {
      "aboutUrl": "http://ex.org/o/{id}",
      "columns": [{"name": "id"}, {"name": "customer"}],
      "foreignKeys": [{"columnReference": "customer",
        "reference": {"resource": "customer.csv", "columnReference": "id"}}]}}]}"#;

#[tokio::test]
async fn uploads_check_csvw_keys_in_standard_mode() {
    let s = server();
    // the orders come first in the upload, and are checked after the customers
    let bad = [
        ("mapping", None, META),
        ("file", Some("orders.csv"), "id,customer\n10,1\n11,2\n"),
        ("file", Some("customer.csv"), "id,name\n1,Ann\n"),
    ];
    let r = send(
        &s.app,
        multipart("/ds/upload?csvwMode=standard&base=http://ex.org/t/", &bad),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    assert!(
        r.text().contains("is not among the values of column id"),
        "{}",
        r.text()
    );
    let good = [
        ("mapping", None, META),
        ("file", Some("orders.csv"), "id,customer\n10,1\n"),
        ("file", Some("customer.csv"), "id,name\n1,Ann\n"),
    ];
    let r = send(
        &s.app,
        multipart("/ds/upload?csvwMode=standard&base=http://ex.org/t/", &good),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(
        select_rows(
            &s.app,
            "SELECT * { ?g a <http://www.w3.org/ns/csvw#TableGroup> ; <http://www.w3.org/ns/csvw#table> ?t }"
        )
        .await,
        2
    );
    // one table group for the two tables of the load
    assert_eq!(
        select_rows(
            &s.app,
            "SELECT DISTINCT ?g { ?g a <http://www.w3.org/ns/csvw#TableGroup> }"
        )
        .await,
        1
    );
    // keys without standard mode, and a duplicate primary key
    let dup = [
        ("mapping", None, META),
        ("file", Some("customer.csv"), "id,name\n1,Ann\n1,Bo\n"),
    ];
    let r = send(
        &s.app,
        multipart("/ds/upload?csvwCheck=keys&base=http://ex.org/t/", &dup),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    assert!(r.text().contains("same primary key"), "{}", r.text());
    let r = send(
        &s.app,
        multipart(
            "/ds/upload?csvwMode=standard&base=http://ex.org/t/",
            &[("file", Some("a.csv"), "x\n1\n")],
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
}

#[tokio::test]
async fn templates_read_the_dataset_with_lookup() {
    let s = server();
    let r = send(
        &s.app,
        req(
            "POST",
            "/ds/data",
            Some("text/turtle"),
            "<http://ex.org/country/de> <http://ex.org/isoCode> \"DE\" .",
        ),
    )
    .await;
    assert!(r.status.is_success(), "{}", r.text());
    let template = "PREFIX ex: <http://ex.org/>\nCONSTRUCT { ?p ex:country ?c } WHERE { BIND(IRI(CONCAT(\"http://ex.org/p/\", ?id)) AS ?p) ?c ex:isoCode ?code }";
    let parts = [
        ("template", None, template),
        ("file", Some("people.csv"), "id,code\n1,DE\n"),
    ];
    let r = send(&s.app, multipart("/ds/upload?lookup=true", &parts)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert!(
        r.json()["tables"][0]["lookupCommit"].is_u64(),
        "{}",
        r.text()
    );
    assert_eq!(
        select_rows(
            &s.app,
            "SELECT * { <http://ex.org/p/1> <http://ex.org/country> <http://ex.org/country/de> }"
        )
        .await,
        1
    );
    // lookup belongs to templates
    let r = send(
        &s.app,
        multipart(
            "/ds/upload?lookup=true&base=http://e/",
            &[("file", Some("a.csv"), "x\n1\n")],
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
}

#[tokio::test]
async fn graph_store_writes_take_csv_bodies() {
    let s = server();
    // without a mapping a table is not RDF
    let r = send(
        &s.app,
        req("PUT", "/ds/data?graph=urn:g", Some("text/csv"), PEOPLE),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNSUPPORTED_MEDIA_TYPE, "{}", r.text());
    // the default mapping
    let r = send(
        &s.app,
        req(
            "PUT",
            "/ds/data?graph=urn:g&base=http://e/&key=id",
            Some("text/csv"),
            PEOPLE,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(count_graph(&s.app, "urn:g").await, 6);
    // a stored mapping whose only source is the body; its triples go into the graph
    let r = send(
        &s.app,
        req(
            "PUT",
            "/api/v1/datasets/ds/mappings/one",
            Some("application/yaml"),
            ONE_TABLE,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let r = send(
        &s.app,
        req(
            "PUT",
            "/ds/data?graph=urn:g&mapping=one",
            Some("text/csv"),
            PEOPLE,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(count_graph(&s.app, "urn:g").await, 2);
    let r = send(
        &s.app,
        req(
            "POST",
            "/ds/data?graph=urn:g&mapping=one",
            Some("text/csv"),
            "id,name,city\n3,Cy,b\n",
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    assert_eq!(count_graph(&s.app, "urn:g").await, 3);
    // DELETE with a body removes the mapped triples
    let r = send(
        &s.app,
        req(
            "DELETE",
            "/ds/data?graph=urn:g&mapping=one",
            Some("text/csv"),
            "id,name,city\n1,Ann,b\n",
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["count"], 1);
    assert_eq!(count_graph(&s.app, "urn:g").await, 2);
    // a mapping with its own named graphs cannot write into another
    let r = send(
        &s.app,
        req(
            "PUT",
            "/api/v1/datasets/ds/mappings/graphs",
            Some("application/yaml"),
            YARRRML,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let r = send(
        &s.app,
        req(
            "PUT",
            "/ds/data?graph=urn:g&mapping=graphs&source=people.csv",
            Some("text/csv"),
            PEOPLE,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    // and a mapping that reads two files needs source=NAME
    let r = send(
        &s.app,
        req(
            "PUT",
            "/ds/data?graph=urn:g&mapping=graphs",
            Some("text/csv"),
            PEOPLE,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    assert!(r.text().contains("source=NAME"), "{}", r.text());
    // the default graph, with a mapping into the default graph
    let r = send(
        &s.app,
        req(
            "POST",
            "/ds/data?default&mapping=one",
            Some("text/csv"),
            PEOPLE,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    assert_eq!(
        select_rows(
            &s.app,
            "SELECT * { <http://ex.org/person/1> <http://ex.org/name> \"Ann\" }"
        )
        .await,
        1
    );
}

#[cfg(feature = "mapping-sqlite")]
#[tokio::test]
async fn r2rml_mappings_read_the_servers_connections() {
    let s = server();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("shop.sqlite");
    let c = sparkles::mapping::rusqlite::Connection::open(&db).unwrap();
    c.execute_batch(
        "CREATE TABLE customer (id INTEGER PRIMARY KEY, name TEXT); INSERT INTO customer VALUES (1, 'Ann');",
    )
    .unwrap();
    drop(c);
    let r2rml = r#"@prefix rr: <http://www.w3.org/ns/r2rml#> .
<#c> rr:logicalTable [ rr:tableName "customer" ] ;
  rr:subjectMap [ rr:template "http://ex.org/c/{id}" ] ;
  rr:predicateObjectMap [ rr:predicate <http://ex.org/name> ; rr:objectMap [ rr:column "name" ] ] .
"#;
    // stored before the connection exists: a warning, and a run that fails
    let r = send(
        &s.app,
        req(
            "PUT",
            "/api/v1/datasets/ds/mappings/shop",
            Some("text/turtle"),
            r2rml,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    assert!(
        r.text().contains("connections settings do not declare"),
        "{}",
        r.text()
    );
    let r = send(
        &s.app,
        req("POST", "/api/v1/datasets/ds/mappings/shop/run", None, ""),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    // a relative path and a PostgreSQL connection are refused
    let bad =
        serde_json::json!({"connections": {"shop": {"kind": "sqlite", "path": "shop.sqlite"}}});
    let r = send(
        &s.app,
        req(
            "PATCH",
            "/api/v1/server/settings/connections",
            Some("application/json"),
            bad.to_string(),
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    let ok = serde_json::json!({"connections": {"shop": {"kind": "sqlite", "path": db.to_str().unwrap()}}});
    let r = send(
        &s.app,
        req(
            "PATCH",
            "/api/v1/server/settings/connections",
            Some("application/json"),
            ok.to_string(),
        ),
    )
    .await;
    assert!(r.status.is_success(), "{}", r.text());
    let r = send(
        &s.app,
        req("POST", "/api/v1/datasets/ds/mappings/shop/run", None, ""),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(
        select_rows(
            &s.app,
            "SELECT * { <http://ex.org/c/1> <http://ex.org/name> \"Ann\" }"
        )
        .await,
        1
    );
}

#[tokio::test(start_paused = true)]
async fn queued_mapping_returns_a_cancellable_task_and_does_not_publish_on_cancel() {
    use std::time::Duration;
    let s = server();
    let r = send(
        &s.app,
        req(
            "PUT",
            "/api/v1/datasets/ds/mappings/people",
            Some("application/yaml"),
            ONE_TABLE,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    s.state.task_queue.set_max(1);
    let (release, wait) = std::sync::mpsc::channel();
    let (finished, done) = tokio::sync::oneshot::channel();
    s.state.start_task("hold", "ds", move |_| {
        wait.recv_timeout(Duration::from_secs(30))?;
        let _ = finished.send(());
        Ok("released".into())
    });
    let parts = [("file", Some("people.csv"), PEOPLE)];
    let r = send(
        &s.app,
        multipart("/api/v1/datasets/ds/mappings/people/run", &parts),
    )
    .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    let task = r.json();
    assert_eq!(task["kind"], "mapping");
    assert_eq!(task["state"], "queued");
    let path = format!("/api/v1/server/tasks/{}", task["id"].as_str().unwrap());
    let r = send(&s.app, req("POST", &format!("{path}/cancel"), None, "")).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    assert_eq!(r.json()["state"], "cancelled");
    release.send(()).unwrap();
    done.await.unwrap();
    let r = send(
        &s.app,
        req("GET", "/api/v1/datasets/ds/mappings/people", None, ""),
    )
    .await;
    assert!(r.json()["lastRun"].is_null());
    assert_eq!(
        select_rows(&s.app, "SELECT * { ?s <http://ex.org/name> ?o }").await,
        0
    );
}

#[tokio::test]
async fn stored_template_keeps_lookup_nodes_and_scopes_fresh_nodes() {
    let s = server();
    let r = send(
        &s.app,
        req(
            "POST",
            "/ds/data",
            Some("text/turtle"),
            "[] <urn:code> \"A\" .",
        ),
    )
    .await;
    assert!(r.status.is_success(), "{}", r.text());
    let template =
        "CONSTRUCT { ?c <urn:related> [ <urn:value> ?id ] } WHERE { ?c <urn:code> ?code }";
    let r = send(
        &s.app,
        req(
            "PUT",
            "/api/v1/datasets/ds/mappings/link",
            Some("application/sparql-query"),
            template,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let parts = [
        ("file", Some("a.csv"), "id,code\n1,A\n"),
        ("file", Some("b.csv"), "id,code\n2,A\n"),
    ];
    for (params, expected) in [("&dryRun=true", 0), ("", 2), ("&mode=replace", 2)] {
        let url =
            format!("/api/v1/datasets/ds/mappings/link/run?lookup=true&graph=urn:links{params}");
        let r = send(&s.app, multipart(&url, &parts)).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        let q = r#"SELECT DISTINCT ?fresh { ?country <urn:code> "A" . GRAPH <urn:links> { ?country <urn:related> ?fresh . ?fresh <urn:value> ?id } }"#;
        assert_eq!(select_rows(&s.app, q).await, expected);
    }
}

/// Templates that link a table to the stored node with a code.
const LINK_COUNTRY: &str =
    "CONSTRUCT { ?c <urn:related> [ <urn:value> ?id ] } WHERE { ?c <urn:code> ?code }";

#[tokio::test]
async fn uploads_with_lookup_keep_stored_nodes_and_scope_each_file() {
    let s = server();
    let seed = "[] <urn:code> \"A\" .";
    let r = send(&s.app, req("POST", "/ds/data", Some("text/turtle"), seed)).await;
    assert!(r.status.is_success(), "{}", r.text());
    let (_, label) = blank_with_code(&s.app).await;
    // an RDF file beside the tables uses the engine's own label for the stored node
    let forged =
        format!("_:t0b0q0x{label} <urn:forged> <urn:x> .\n_:{label} <urn:forged> <urn:y> .\n");
    let parts = [
        ("template", None, LINK_COUNTRY),
        ("file", Some("a.csv"), "id,code\n1,A\n"),
        ("file", Some("b.csv"), "id,code\n2,A\n"),
        ("file", Some("client.nt"), forged.as_str()),
    ];
    for expected in [2, 4] {
        let r = send(&s.app, multipart("/ds/upload?lookup=true", &parts)).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        let q = r#"SELECT DISTINCT ?fresh { ?c <urn:code> "A" ; <urn:related> ?fresh . ?fresh <urn:value> ?id }"#;
        assert_eq!(select_rows(&s.app, q).await, expected);
        let forged = r#"SELECT * { ?c <urn:code> "A" ; <urn:forged> ?o }"#;
        assert_eq!(select_rows(&s.app, forged).await, 0);
    }
}

/// The number of nodes with the code `A`, and the label of one of them.
async fn blank_with_code(app: &axum::Router) -> (usize, String) {
    let q = "/ds/query?query=SELECT%20%3Fc%20%7B%20%3Fc%20%3Curn%3Acode%3E%20%22A%22%20%7D";
    let r = send(app, req("GET", q, None, "")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let body = r.json();
    let rows = body["results"]["bindings"].as_array().unwrap();
    let label = rows[0]["c"]["value"].as_str().unwrap();
    (rows.len(), label.trim_start_matches("_:").to_owned())
}

#[tokio::test]
async fn graph_store_tables_with_lookup_keep_stored_nodes() {
    let s = server();
    let seed = "[] <urn:code> \"A\" .";
    let r = send(&s.app, req("POST", "/ds/data", Some("text/turtle"), seed)).await;
    assert!(r.status.is_success(), "{}", r.text());
    let template = "CONSTRUCT { ?c <urn:id> ?id ; <urn:related> [ <urn:value> ?id ] } WHERE { ?c <urn:code> ?code }";
    let r = send(
        &s.app,
        req(
            "PUT",
            "/api/v1/datasets/ds/mappings/link",
            Some("application/sparql-query"),
            template,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let url = "/ds/data?graph=urn:links&mapping=link&lookup=true";
    let linked = r#"SELECT * { ?c <urn:code> "A" . GRAPH <urn:links> { ?c <urn:id> ?id } }"#;
    let fresh = "SELECT DISTINCT ?n { GRAPH <urn:links> { ?n <urn:value> ?id } }";
    for (method, body, rows) in [
        ("POST", "id,code\n1,A\n", 1),
        ("POST", "id,code\n2,A\n", 2),
        ("PUT", "id,code\n3,A\n", 1),
    ] {
        let r = send(&s.app, req(method, url, Some("text/csv"), body)).await;
        assert!(r.status.is_success(), "{method}: {}", r.text());
        assert_eq!(select_rows(&s.app, linked).await, rows, "{method}");
        assert_eq!(select_rows(&s.app, fresh).await, rows, "{method}");
    }
    // DELETE finds the triple of the stored node, and a new node matches nothing
    let body = "id,code\n3,A\n";
    let r = send(&s.app, req("DELETE", url, Some("text/csv"), body)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["count"], 1, "{}", r.text());
    assert_eq!(select_rows(&s.app, linked).await, 0);
    assert_eq!(select_rows(&s.app, fresh).await, 1);
}

#[tokio::test]
async fn graph_store_delete_with_lookup_finds_stored_nodes_in_triple_terms() {
    let s = server();
    let seed = "[] <urn:code> \"A\" .";
    let r = send(&s.app, req("POST", "/ds/data", Some("text/turtle"), seed)).await;
    assert!(r.status.is_success(), "{}", r.text());
    // a stored node in the triple term, one two levels deep, and a new node beside one
    let template = "CONSTRUCT {
        <urn:r> <urn:says> <<( ?c <urn:id> ?id )>> ;
            <urn:deep> <<( ?c <urn:in> <<( <urn:x> <urn:is> ?c )>> )>> ;
            <urn:fresh> <<( ?c <urn:near> _:n )>> .
    } WHERE { ?c <urn:code> ?code }";
    let kind = Some("application/sparql-query");
    let r = send(
        &s.app,
        req("PUT", "/api/v1/datasets/ds/mappings/terms", kind, template),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let url = "/ds/data?graph=urn:links&mapping=terms&lookup=true";
    let body = "id,code\n1,A\n";
    let r = send(&s.app, req("POST", url, Some("text/csv"), body)).await;
    assert!(r.status.is_success(), "{}", r.text());
    let all = "SELECT * { GRAPH <urn:links> { ?s ?p ?o } }";
    assert_eq!(select_rows(&s.app, all).await, 3);
    let r = send(&s.app, req("DELETE", url, Some("text/csv"), body)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["count"], 2, "{}", r.text());
    assert_eq!(select_rows(&s.app, all).await, 1);
    let fresh = "SELECT * { GRAPH <urn:links> { <urn:r> <urn:fresh> ?o } }";
    assert_eq!(select_rows(&s.app, fresh).await, 1);
}

#[tokio::test]
async fn cancelling_a_mapping_run_stops_the_templates_running_query() {
    use std::time::{Duration, Instant};
    let s = server();
    // the pairs of a long chain take far longer to count than this test may last
    let mut chain = String::new();
    for i in 0..30_000 {
        chain.push_str(&format!("<urn:n{i}> <urn:next> <urn:n{}> .\n", i + 1));
    }
    let r = send(&s.app, req("POST", "/ds/data", Some("text/turtle"), &chain)).await;
    assert!(r.status.is_success(), "{}", r.text());
    let template = "CONSTRUCT { <urn:result> <urn:pairs> ?n ; <urn:of> ?id } WHERE {
        { SELECT (COUNT(*) AS ?n) WHERE { ?x <urn:next>* ?y } } }";
    let kind = Some("application/sparql-query");
    let r = send(
        &s.app,
        req("PUT", "/api/v1/datasets/ds/mappings/pairs", kind, template),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let parts = [("file", Some("a.csv"), "id\n1\n")];
    let run = send(
        &s.app,
        multipart("/api/v1/datasets/ds/mappings/pairs/run?lookup=true", &parts),
    );
    tokio::pin!(run);
    let running = async {
        loop {
            let running =
                s.state.tasks.lock().iter().find_map(|t| {
                    (t.kind == "mapping" && t.state == "running").then(|| t.id.clone())
                });
            match running {
                Some(id) => {
                    // one row is one batch, so after this the run is in the query
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    break id;
                }
                None => tokio::time::sleep(Duration::from_millis(5)).await,
            }
        }
    };
    let limit = Duration::from_secs(30);
    let id = tokio::select! {
        r = &mut run => panic!("the run ended before its cancellation: {} {}", r.status, r.text()),
        id = tokio::time::timeout(limit, running) => id.unwrap_or_else(|_| {
            panic!("no running mapping task: {:?}", s.state.tasks.lock())
        }),
    };
    let r = send(
        &s.app,
        req(
            "POST",
            &format!("/api/v1/server/tasks/{id}/cancel"),
            None,
            "",
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    let cancelled = Instant::now();
    let r = tokio::time::timeout(limit, run)
        .await
        .unwrap_or_else(|_| panic!("the cancelled run did not end: {:?}", s.state.tasks.lock()));
    let took = cancelled.elapsed();
    assert!(took < Duration::from_secs(5), "{took:?}");
    assert!(!r.status.is_success(), "{}", r.text());
    let task = super::tasks::wait_done(&s.state, &id).await;
    assert_eq!(task.state, "cancelled");
    let q = "SELECT * { <urn:result> ?p ?o }";
    assert_eq!(select_rows(&s.app, q).await, 0);
}

#[tokio::test]
async fn deleting_the_branch_during_a_conversion_refuses_the_run() {
    let s = super::server_with_type(sparkles_runtime::state::DbType::Persistent);
    for (name, kind, text) in [
        ("people", "application/yaml", ONE_TABLE),
        ("link", "application/sparql-query", LINK_COUNTRY),
    ] {
        let url = format!("/api/v1/datasets/ds/mappings/{name}");
        let r = send(&s.app, req("PUT", &url, Some(kind), text)).await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    }
    let ds = s.state.get("ds").unwrap();
    for (run, file, body) in [
        ("people/run?branch=dev", "people.csv", PEOPLE),
        ("people/run?branch=dev&mode=replace", "people.csv", PEOPLE),
        ("people/run?branch=dev&dryRun=true", "people.csv", PEOPLE),
        ("link/run?branch=dev&lookup=true", "a.csv", "id,code\n1,A\n"),
    ] {
        ds.store.create_branch("dev", &Default::default()).unwrap();
        let store = ds.clone();
        // the run has passed its first check of the branch when this deletes it
        crate::mappings::CONVERTED.lock().push((
            ds.store.dataset_id(),
            Box::new(move || store.store.delete_branch("dev", true).unwrap()),
        ));
        let parts = [("file", Some(file), body)];
        let r = send(
            &s.app,
            multipart(&format!("/api/v1/datasets/ds/mappings/{run}"), &parts),
        )
        .await;
        assert_eq!(
            r.status,
            StatusCode::PRECONDITION_FAILED,
            "{run}: {}",
            r.text()
        );
        assert_eq!(r.json()["code"], "precondition-failed", "{run}");
        assert!(ds.store.branch_id_of("dev").is_err(), "{run}");
    }
}

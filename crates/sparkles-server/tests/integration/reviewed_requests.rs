//! Review a read or a write, replace its target, then dispatch over real HTTP.

use crate::common;
use reqwest::{Client, RequestBuilder, StatusCode};
use serde_json::{Value, json};

struct Server {
    _child: common::ServerProcess,
    _dir: tempfile::TempDir,
    url: String,
    client: Client,
}

impl Server {
    fn start() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let (child, port) = common::ServerProcess::start(
            common::serve()
                .args(["--mem", "review", "--data-dir"])
                .arg(dir.path()),
            &dir.path().join("server.log"),
        );
        common::wait_ready(port);
        Self {
            _child: child,
            _dir: dir,
            url: format!("http://127.0.0.1:{port}"),
            client: Client::new(),
        }
    }

    fn post(&self, path: &str) -> RequestBuilder {
        self.client.post(format!("{}{path}", self.url))
    }

    async fn ask(&self, target: &str, pattern: &str) -> bool {
        let r = self
            .client
            .post(format!("{}/{target}/sparql", self.url))
            .header("content-type", "application/sparql-query")
            .body(format!("ASK {{ {pattern} }}"))
            .header("accept", "application/sparql-results+json");
        answer(r).await["boolean"].as_bool().unwrap()
    }
}

async fn answer(req: RequestBuilder) -> Value {
    let res = req.send().await.unwrap();
    let status = res.status();
    let text = res.text().await.unwrap();
    assert!(status.is_success(), "{status}: {text}");
    serde_json::from_str(&text).unwrap()
}

#[tokio::test]
async fn saved_read_cannot_become_an_update_even_when_version_is_reused() {
    let s = Server::start();
    let def = format!("{}/api/v1/datasets/review/stored-queries/selected", s.url);
    let read = answer(
        s.client
            .put(&def)
            .header("content-type", "application/json")
            .body(json!({"query":"ASK { ?s ?p ?o }"}).to_string()),
    )
    .await;
    let digest = read["version"]["digest"].as_str().unwrap();
    let run = || {
        s.post("/api/v1/datasets/review/stored-queries/selected/run?version=1")
            .header("accept", "application/sparql-results+json")
            .header("sparkles-query-digest", digest)
    };
    let update = || {
        s.client
            .put(&def)
            .header("content-type", "application/json")
            .body(
                json!({
                    "kind":"update", "query":"INSERT DATA { <urn:s> <urn:p> <urn:o> }"
                })
                .to_string(),
            )
    };
    assert_eq!(answer(update()).await["version"]["version"], 2);
    assert_eq!(answer(run()).await["boolean"], false);
    s.client
        .delete(&def)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let replacement = answer(update()).await;
    assert_eq!(replacement["version"]["version"], 1);
    for req in [
        run(),
        s.post("/api/v1/datasets/review/stored-queries/selected/run?version=1&at=head"),
        s.post("/api/v1/datasets/review/stored-queries/selected/run?version=1")
            .header(
                "sparkles-query-digest",
                replacement["version"]["digest"].as_str().unwrap(),
            ),
    ] {
        let refusal = req.send().await.unwrap();
        assert!(
            matches!(
                refusal.status(),
                StatusCode::PRECONDITION_FAILED | StatusCode::BAD_REQUEST
            ),
            "{refusal:?}"
        );
    }
    assert!(!s.ask("review", "?s ?p ?o").await);
}

#[tokio::test]
async fn reviewed_apply_checks_branch_uuid_and_head_independently() {
    let s = Server::start();
    let branches = "/api/v1/datasets/review/branches";
    let fork = || {
        s.post(branches)
            .header("content-type", "application/json")
            .body(r#"{"name":"draft"}"#)
    };
    let original = answer(fork()).await;
    let path = "/review@draft/update";
    let update = "INSERT DATA { GRAPH <urn:g> { <urn:s> <urn:p> <urn:o> } }";
    let preview = answer(
        s.post(path)
            .header(
                "content-type",
                "application/vnd.sparkles.update-preview+json",
            )
            .body(json!({"previewUpdate":update,"graph":"urn:g"}).to_string()),
    )
    .await;
    assert_eq!(preview["outcome"], "commit");
    assert_eq!(preview["branchId"], original["id"]);
    assert_eq!(preview["head"], original["head"]);
    let apply = |id: &str| {
        s.post(path)
            .header("content-type", "application/vnd.sparkles.update-apply+json")
            .header("if-match", format!("W/\"{id}:{}:ttl\"", preview["head"]))
            .body(
                json!({"applyUpdate":update,"datasetId":preview["datasetId"],"graph":"urn:g"})
                    .to_string(),
            )
    };
    s.client
        .delete(format!("{}{branches}/draft?force=true", s.url))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let replacement = answer(fork()).await;
    assert_eq!(replacement["head"], original["head"]);
    assert_ne!(replacement["id"], original["id"]);
    for branch in [&original, &replacement] {
        if branch == &replacement {
            s.post(path)
                .header("content-type", "application/sparql-update")
                .body("INSERT DATA { <urn:other> <urn:p> 1 }")
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap();
        }
        let refusal = apply(branch["id"].as_str().unwrap()).send().await.unwrap();
        assert_eq!(refusal.status(), StatusCode::PRECONDITION_FAILED);
        assert_eq!(
            serde_json::from_str::<Value>(&refusal.text().await.unwrap()).unwrap()["code"],
            "precondition-failed"
        );
        for target in ["review", "review@draft"] {
            assert!(!s.ask(target, "GRAPH <urn:g> { ?s ?p ?o }").await);
        }
        let head = |name: &str| s.client.get(format!("{}{branches}/{name}", s.url));
        assert_eq!(answer(head("main")).await["head"], original["head"]);
        assert_eq!(
            answer(head("draft")).await["head"],
            original["head"].as_u64().unwrap() + u64::from(branch == &replacement)
        );
    }
}

#[cfg(feature = "shacl")]
impl Server {
    async fn guarded(&self, data: &str, shapes: &str) {
        self.post("/review/update")
            .header("content-type", "application/sparql-update")
            .body(data.to_owned())
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        answer(
            self.client
                .put(format!(
                    "{}/api/v1/datasets/review/settings/validation",
                    self.url
                ))
                .header("content-type", "application/json")
                .body(
                    json!({"mode":"warn","shapes":{"inline":shapes},"dataGraph":["urn:g"]})
                        .to_string(),
                ),
        )
        .await;
    }
}

#[cfg(feature = "shacl")]
#[tokio::test]
async fn preview_reports_the_requested_focus_separately_from_the_overall_decision() {
    let s = Server::start();
    s.guarded(
        "INSERT DATA { GRAPH <urn:g> { <urn:a> a <urn:C> . <urn:b> a <urn:C> } }",
        r#"@prefix sh: <http://www.w3.org/ns/shacl#> .
        <urn:S> a sh:NodeShape ; sh:targetClass <urn:C> ;
            sh:property [ sh:path <urn:p> ; sh:minCount 1 ] ."#,
    )
    .await;
    let text = "INSERT DATA { GRAPH <urn:g> { <urn:a> <urn:p> 1 } }";
    let preview = |node: &str| {
        s.post("/review/update?changes=20")
            .header(
                "content-type",
                "application/vnd.sparkles.update-preview+json",
            )
            .body(json!({"previewUpdate":text,"focus":[node],"graph":"urn:g"}).to_string())
    };
    let report = answer(preview("<urn:a>")).await;
    assert_eq!(report["validation"]["total"], 1, "{report}");
    let focused = &report["validation"]["focused"];
    assert_eq!(focused["nodes"][0]["value"], "urn:a");
    assert_eq!(focused["conforms"], true);
    assert_eq!(focused["results"], json!([]));
    let other = answer(preview("<urn:b>")).await;
    assert_eq!(
        other["validation"]["focused"]["results"][0]["focusNode"]["value"],
        "urn:b"
    );
    let bad = s
        .post("/review/update")
        .header("content-type", "application/vnd.sparkles.update-apply+json")
        .header(
            "if-match",
            format!(
                "W/\"{}:{}:ttl\"",
                report["branchId"].as_str().unwrap(),
                report["head"]
            ),
        )
        .body(
            json!({"applyUpdate":text,"datasetId":report["datasetId"],"graph":"default"})
                .to_string(),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), StatusCode::FORBIDDEN);
    assert!(
        !s.ask("review", "GRAPH <urn:g> { <urn:a> <urn:p> ?v }")
            .await
    );
}

#[cfg(feature = "shacl")]
#[tokio::test]
async fn scoped_forms_keep_lists_and_nested_values_in_the_selected_graph() {
    let s = Server::start();
    s.guarded(
        r#"INSERT DATA {
            <urn:a> a <urn:Other> ; <urn:items> ( <urn:other> ) ; <urn:child> [ <urn:name> "outside" ] .
            GRAPH <urn:g> {
               <urn:a> a <urn:C> ; <urn:items> ( <urn:one> ) ; <urn:child> [ <urn:name> "inside" ] .
            }
        }"#,
        r#"@prefix sh: <http://www.w3.org/ns/shacl#> .
        <urn:S> a sh:NodeShape ; sh:targetClass <urn:C> ;
            sh:property [ sh:path <urn:child> ; sh:node <urn:Child> ] ;
            sh:property [ sh:path <urn:items> ; sh:memberShape [ sh:nodeKind sh:IRI ] ] .
        <urn:Child> sh:property [ sh:path <urn:name> ; sh:minCount 1 ] ."#,
    ).await;
    let fork = || {
        s.post("/api/v1/datasets/review/branches")
            .header("content-type", "application/json")
            .body(r#"{"name":"draft"}"#)
    };
    let original = answer(fork()).await;
    let model = || {
        s.client.get(format!(
            "{}/api/v1/datasets/review/forms?branch=draft&focus=urn:a&graph=urn:g&nested=true",
            s.url
        ))
    };
    let res = model().send().await.unwrap().error_for_status().unwrap();
    let tag = res.headers()["etag"].to_str().unwrap().to_owned();
    let m: Value = serde_json::from_str(&res.text().await.unwrap()).unwrap();
    assert_eq!(m["types"], json!(["urn:C"]), "{m}");
    assert_eq!(m["graph"], "urn:g");
    assert_eq!(m["nestedNodes"].as_array().unwrap().len(), 1, "{m}");
    assert!(!m.to_string().contains("outside"));
    let name = json!({"type":"literal","value":"inside"});
    let request = json!({
        "graph":"urn:g", "focus":"urn:a", "branch":"draft",
        "changes":[{"field":"<urn:items>","list":[{"type":"uri","value":"urn:two"}]}],
        "expect":{"<urn:items>":[{"type":"uri","value":"urn:one"}]},
        "nested":[{"node":m["nestedNodes"][0]["term"],"field":"<urn:child>",
            "changes":[{"field":"<urn:name>","remove":[name],"add":[{"type":"literal","value":"edited"}]}],
            "expect":{"<urn:name>":[name]}}]
    });
    let form = |op: &str| {
        s.post(&format!("/api/v1/datasets/review/forms/{op}"))
            .header("content-type", "application/json")
            .body(request.to_string())
    };
    assert_eq!(
        form("save").send().await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );
    let check = answer(form("check").header("if-match", &tag)).await;
    assert_eq!(
        check["preview"]["graphs"].as_array().unwrap().len(),
        1,
        "{check}"
    );
    assert_eq!(check["preview"]["graphs"][0]["graph"], "urn:g");
    assert_eq!(check["validation"]["conforms"], true);
    s.client
        .delete(format!(
            "{}/api/v1/datasets/review/branches/draft?force=true",
            s.url
        ))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let new = answer(fork()).await;
    assert_eq!(new["head"], original["head"]);
    assert_ne!(new["id"], original["id"]);
    for op in ["check", "save"] {
        assert_eq!(
            form(op)
                .header("if-match", &tag)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::PRECONDITION_FAILED
        );
    }
    let res = model().send().await.unwrap();
    let current = res.headers()["etag"].to_str().unwrap();
    let saved = answer(form("save").header("if-match", current)).await;
    assert_eq!(saved["committed"], true);
    assert_eq!(
        form("save")
            .header("if-match", current)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::PRECONDITION_FAILED
    );
    let changes = r#"GRAPH <urn:g> { <urn:a> <urn:items> ( <urn:two> ) ; <urn:child> [ <urn:name> "edited" ] }"#;
    assert!(s.ask("review@draft", changes).await);
    assert!(!s.ask("review", changes).await);
    assert!(
        s.ask(
            "review@draft",
            r#"<urn:a> <urn:items> ( <urn:other> ) ; <urn:child> [ <urn:name> "outside" ]"#
        )
        .await
    );
}

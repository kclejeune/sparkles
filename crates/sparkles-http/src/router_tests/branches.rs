//! Branches and merges over HTTP: the acceptance examples of F09 that the router
//! serves (create and isolate, the path form, merges and conflicts, protection,
//! deletion, inherited commits, diffs across branches, clones of a branch).

use super::*;
use serde_json::json;
use std::path::Path;

pub(super) fn open(dir: &Path) -> Arc<AppState> {
    Arc::new(AppState::new(dir, StoreOptions::default(), Duration::from_secs(30)).unwrap())
}

pub(super) async fn update(app: &Router, ds: &str, text: &str) -> (Resp, axum::http::HeaderMap) {
    let path = match ds.split_once('?') {
        Some((d, q)) => format!("/{d}/update?{q}"),
        None => format!("/{ds}/update"),
    };
    send_h(
        app,
        Request::post(path)
            .header(header::CONTENT_TYPE, "application/sparql-update")
            .body(Body::from(text.to_string()))
            .unwrap(),
    )
    .await
}

/// The subjects of `?s <urn:p> ?o` and `?s <urn:age> ?o`, sorted.
pub(super) async fn subjects(app: &Router, path: &str) -> Vec<String> {
    let r = send(
        app,
        Request::post(path)
            .header(header::CONTENT_TYPE, "application/sparql-query")
            .header(header::ACCEPT, "application/sparql-results+json")
            .body(Body::from("SELECT ?s { ?s ?p ?o } ORDER BY ?s"))
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{path}: {}", r.text());
    let mut v: Vec<String> = r.json()["results"]["bindings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["s"]["value"].as_str().unwrap().to_string())
        .collect();
    v.dedup();
    v
}

pub(super) async fn json_req(
    app: &Router,
    method: &str,
    path: &str,
    body: J,
) -> (Resp, axum::http::HeaderMap) {
    send_h(
        app,
        Request::builder()
            .method(method)
            .uri(path)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap(),
    )
    .await
}

pub(super) async fn get(app: &Router, path: &str) -> (Resp, axum::http::HeaderMap) {
    send_h(app, Request::get(path).body(Body::empty()).unwrap()).await
}

/// A persistent `ds` with commits 1 (`<urn:a> <urn:age> 30`) and 2 (`<urn:b>`).
pub(super) async fn setup(dir: &Path) -> (Arc<AppState>, Router) {
    let st = open(dir);
    st.create("ds", DbType::Persistent).unwrap();
    let app = router(st.clone());
    let (r, _) = update(&app, "ds", "INSERT DATA { <urn:a> <urn:age> 30 }").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    update(&app, "ds", "INSERT DATA { <urn:b> <urn:name> \"B\" }").await;
    (st, app)
}

#[tokio::test]
async fn a1_a2_create_isolate_and_the_path_form() {
    let dir = tempfile::tempdir().unwrap();
    let (st, app) = setup(dir.path()).await;
    let (r, h) = json_req(
        &app,
        "POST",
        "/api/v1/datasets/ds/branches",
        json!({ "name": "dev" }),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    assert_eq!(h["location"], "/api/v1/datasets/ds/branches/dev");
    let b = r.json();
    assert_eq!(b["from"]["branch"], "main");
    assert_eq!(b["from"]["seq"], 2);
    assert_eq!(b["storage"]["linked"], true);
    let id = b["id"].as_str().unwrap().to_string();
    let bdir = dir.path().join("databases/ds/branches").join(&id);
    assert!(bdir.join("gen-0001/link.json").exists());

    let (r, h) = update(&app, "ds?branch=dev", "INSERT DATA { <urn:c> <urn:p> 1 }").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(commit_header(&h), 3);
    assert_eq!(h["sparkles-branch"], "dev");
    assert_eq!(h["sparkles-branch-id"], id.as_str());
    let (_, h) = update(&app, "ds", "INSERT DATA { <urn:d> <urn:p> 1 }").await;
    assert_eq!(commit_header(&h), 3);
    assert!(h.get("sparkles-branch").is_none());

    assert_eq!(
        subjects(&app, "/ds/sparql").await,
        ["urn:a", "urn:b", "urn:d"]
    );
    assert_eq!(
        subjects(&app, "/ds/sparql?branch=dev").await,
        ["urn:a", "urn:b", "urn:c"]
    );
    // the path form
    assert_eq!(
        subjects(&app, "/ds@dev/sparql").await,
        ["urn:a", "urn:b", "urn:c"]
    );
    let (r, _) = get(&app, "/ds@dev/sparql?query=ASK%7B%7D&branch=main").await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    let (r, _) = get(&app, "/ds@nope/sparql?query=ASK%7B%7D").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
    assert_eq!(r.json()["code"], "no-such-branch");
    let (r, h) = get(&app, "/ds@dev/data?default").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let etag = h["etag"].to_str().unwrap();
    assert!(etag.starts_with(&format!("W/\"{id}:3:")), "{etag}");
    // the dataset id stays the dataset's
    let main_id = st.get("ds").unwrap().store.dataset_id().to_string();
    assert_eq!(h["sparkles-dataset-id"], main_id.as_str());

    // the branch's history reaches back through main's
    let (r, _) = get(&app, "/api/v1/datasets/ds/commits?branch=dev").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let commits: Vec<(u64, String)> = r.json()["commits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                c["seq"].as_u64().unwrap(),
                c["branch"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    assert_eq!(
        commits,
        [
            (3, "dev".to_string()),
            (2, "main".into()),
            (1, "main".into()),
            (0, "main".into())
        ]
    );
    // the listing, and the dataset's branch count
    let (r, _) = get(&app, "/api/v1/datasets/ds/branches").await;
    let list = r.json();
    let names: Vec<&str> = list["branches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["main", "dev"]);
    let (r, _) = get(&app, "/$/datasets/ds").await;
    assert_eq!(r.json()["branches"], 2);
    // an admin route that takes no branch refuses one
    let (r, _) = get(&app, "/api/v1/datasets/ds/settings/quota?branch=dev").await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
}

#[tokio::test]
async fn a3_a4_fast_forward_and_three_way_merges() {
    let dir = tempfile::tempdir().unwrap();
    let (_st, app) = setup(dir.path()).await;
    json_req(
        &app,
        "POST",
        "/api/v1/datasets/ds/branches",
        json!({ "name": "dev" }),
    )
    .await;
    update(&app, "ds@dev", "INSERT DATA { <urn:c> <urn:p> 1 }").await;
    let (r, _) = json_req(
        &app,
        "POST",
        "/api/v1/datasets/ds/merge",
        json!({"source": "dev", "target": "main", "dryRun": true}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let p = &r.json()["merge"];
    assert_eq!(p["fastForward"], true);
    assert_eq!(p["changes"]["inserted"], 1);
    assert_eq!(p["merged"], false);
    let (r, h) = json_req(
        &app,
        "POST",
        "/api/v1/datasets/ds/merge",
        json!({ "source": "dev" }),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let m = r.json();
    assert_eq!(m["merged"], true);
    assert_eq!(m["commit"]["kind"], "merge");
    assert_eq!(m["commit"]["seq"], 3);
    assert_eq!(m["commit"]["mergedFrom"]["branch"], "dev");
    assert_eq!(m["commit"]["mergedFrom"]["seq"], 3);
    assert_eq!(commit_header(&h), 3);
    assert_eq!(
        subjects(&app, "/ds/sparql").await,
        subjects(&app, "/ds@dev/sparql").await
    );
    let (r, _) = json_req(
        &app,
        "POST",
        "/api/v1/datasets/ds/merge",
        json!({ "source": "dev" }),
    )
    .await;
    assert_eq!(r.json()["upToDate"], true);
    // the merge commit in main's history
    let (r, _) = get(&app, "/api/v1/datasets/ds/commits?limit=1").await;
    let c = &r.json()["commits"][0];
    assert_eq!(c["mergedFrom"]["branch"], "dev");

    // a three-way merge
    update(&app, "ds@dev", "INSERT DATA { <urn:e> <urn:p> 1 }").await;
    update(&app, "ds", "INSERT DATA { <urn:f> <urn:p> 1 }").await;
    let (r, _) = json_req(
        &app,
        "POST",
        "/api/v1/datasets/ds/merge",
        json!({ "source": "dev", "ff": "only" }),
    )
    .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.text());
    assert_eq!(r.json()["code"], "not-fast-forward");
    let (r, _) = json_req(
        &app,
        "POST",
        "/api/v1/datasets/ds/merge",
        json!({ "source": "dev" }),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["fastForward"], false);
    let s = subjects(&app, "/ds/sparql").await;
    for x in ["urn:c", "urn:e", "urn:f"] {
        assert!(s.contains(&x.to_string()), "{x}: {s:?}");
    }
}

#[tokio::test]
async fn a5_a7_conflicts_resolutions_and_stale_heads() {
    let dir = tempfile::tempdir().unwrap();
    let (_st, app) = setup(dir.path()).await;
    json_req(
        &app,
        "POST",
        "/api/v1/datasets/ds/branches",
        json!({ "name": "dev" }),
    )
    .await;
    update(
        &app,
        "ds",
        "DELETE DATA { <urn:a> <urn:age> 30 } ; INSERT DATA { <urn:a> <urn:age> 31 }",
    )
    .await;
    update(
        &app,
        "ds@dev",
        "DELETE DATA { <urn:a> <urn:age> 30 } ; INSERT DATA { <urn:a> <urn:age> 32 }",
    )
    .await;
    let (r, _) = json_req(
        &app,
        "POST",
        "/api/v1/datasets/ds/merge",
        json!({ "source": "dev" }),
    )
    .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.text());
    let c = r.json();
    assert_eq!(c["code"], "merge-conflict");
    assert_eq!(c["conflicts"], 1);
    let cell = &c["cells"][0];
    assert_eq!(cell["subject"], "<urn:a>");
    assert_eq!(cell["predicate"], "<urn:age>");
    assert_eq!(cell["graph"], J::Null);
    let int = |n: u32| format!("\"{n}\"^^<http://www.w3.org/2001/XMLSchema#integer>");
    assert_eq!(cell["base"], json!([int(30)]));
    assert_eq!(cell["ours"], json!([int(31)]));
    assert_eq!(cell["theirs"], json!([int(32)]));
    // the preview reports the same without failing
    let (r, _) = json_req(
        &app,
        "POST",
        "/api/v1/datasets/ds/merge",
        json!({"source": "dev", "dryRun": true}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["conflictCount"], 1);
    // stale heads
    let expect = json!({ "source": c["source"]["seq"], "target": c["target"]["seq"] });
    update(&app, "ds", "INSERT DATA { <urn:g> <urn:p> 1 }").await;
    let (r, _) = json_req(
        &app,
        "POST",
        "/api/v1/datasets/ds/merge",
        json!({ "source": "dev", "expect": expect, "onConflict": "theirs" }),
    )
    .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert_eq!(r.json()["code"], "head-moved");
    // a resolution that covers no conflict
    let (r, _) = json_req(
        &app,
        "POST",
        "/api/v1/datasets/ds/merge",
        json!({ "source": "dev", "resolutions": [
            { "graph": null, "subject": "<urn:b>", "take": "ours" }
        ] }),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(r.json()["code"], "invalid-merge");
    // a cell resolved to given objects
    let (r, _) = json_req(
        &app,
        "POST",
        "/api/v1/datasets/ds/merge",
        json!({ "source": "dev", "resolutions": [
            { "graph": null, "subject": "<urn:a>", "predicate": "<urn:age>",
              "take": "objects", "objects": ["33"] }
        ] }),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["conflicts"]["resolved"], 1);
    let r = send(
        &app,
        Request::get(
            "/ds/sparql?query=SELECT%20%3Fo%20%7B%3Curn%3Aa%3E%20%3Curn%3Aage%3E%20%3Fo%7D",
        )
        .header(header::ACCEPT, "application/sparql-results+json")
        .body(Body::empty())
        .unwrap(),
    )
    .await;
    let v = r.json();
    let b = v["results"]["bindings"].as_array().unwrap();
    assert_eq!(b.len(), 1);
    assert_eq!(b[0]["o"]["value"], "33");
}

#[tokio::test]
async fn a11_a12_protection_and_deletion() {
    let dir = tempfile::tempdir().unwrap();
    let (_st, app) = setup(dir.path()).await;
    json_req(
        &app,
        "POST",
        "/api/v1/datasets/ds/branches",
        json!({ "name": "dev" }),
    )
    .await;
    let (r, _) = json_req(
        &app,
        "PATCH",
        "/api/v1/datasets/ds/branches/main",
        json!({ "protected": true }),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["protected"], true);
    let (r, _) = update(&app, "ds", "INSERT DATA { <urn:x> <urn:p> 1 }").await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    assert_eq!(r.json()["code"], "branch-protected");
    update(&app, "ds@dev", "INSERT DATA { <urn:c> <urn:p> 1 }").await;
    let (r, _) = json_req(
        &app,
        "POST",
        "/api/v1/datasets/ds/merge",
        json!({ "source": "dev" }),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    json_req(
        &app,
        "PATCH",
        "/api/v1/datasets/ds/branches/main",
        json!({ "protected": false, "note": "open" }),
    )
    .await;
    // deletion: unmerged, forced, main, children
    update(&app, "ds@dev", "INSERT DATA { <urn:d> <urn:p> 1 }").await;
    let del = |path: &'static str| {
        let app = app.clone();
        async move { send(&app, Request::delete(path).body(Body::empty()).unwrap()).await }
    };
    let r = del("/api/v1/datasets/ds/branches/dev").await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.text());
    assert_eq!(r.json()["code"], "unmerged");
    let r = del("/api/v1/datasets/ds/branches/main").await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    json_req(
        &app,
        "POST",
        "/api/v1/datasets/ds/branches",
        json!({ "name": "child", "from": "dev" }),
    )
    .await;
    let r = del("/api/v1/datasets/ds/branches/dev?force=true").await;
    assert_eq!(r.json()["code"], "has-children");
    let r = del("/api/v1/datasets/ds/branches/child?force=true").await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let r = del("/api/v1/datasets/ds/branches/dev?force=true").await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text());
    let (r, _) = get(&app, "/api/v1/datasets/ds/branches/dev").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert_eq!(
        std::fs::read_dir(dir.path().join("databases/ds/branches"))
            .unwrap()
            .count(),
        0
    );
}

#[tokio::test]
async fn a14_a20_a19_inherited_commits_diffs_and_clones() {
    let dir = tempfile::tempdir().unwrap();
    let (st, app) = setup(dir.path()).await;
    json_req(
        &app,
        "POST",
        "/api/v1/datasets/ds/branches",
        json!({ "name": "dev" }),
    )
    .await;
    update(&app, "ds@dev", "INSERT DATA { <urn:c> <urn:p> 1 }").await;
    update(&app, "ds", "INSERT DATA { <urn:d> <urn:p> 1 }").await;
    // commit 1 of dev is main's
    assert_eq!(
        subjects(&app, "/ds/sparql?branch=dev&at=1").await,
        ["urn:a"]
    );
    // the diff from main's head to dev's
    let (r, _) = get(
        &app,
        "/api/v1/datasets/ds/diff?fromBranch=main&toBranch=dev&quads=true",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let d = r.json();
    assert_eq!(d["added"], 1);
    assert_eq!(d["removed"], 1);
    let ops: Vec<String> = d["quads"]
        .as_array()
        .unwrap()
        .iter()
        .map(|q| {
            format!(
                "{}{}",
                q["op"].as_str().unwrap(),
                q["subject"].as_str().unwrap()
            )
        })
        .collect();
    assert_eq!(ops, ["-<urn:d>", "+<urn:c>"]);
    // a clone of the branch at its commit 3
    let (r, _) = send_h(
        &app,
        Request::post("/api/v1/datasets/ds/clone?name=x&branch=dev&at=3")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    let id = r.json()["id"].as_str().unwrap().to_string();
    let t0 = std::time::Instant::now();
    loop {
        let t = st
            .tasks
            .lock()
            .iter()
            .find(|t| t.id == id)
            .cloned()
            .unwrap();
        if t.state != "running" && t.state != "queued" {
            assert_eq!(t.state, "done", "{t:?}");
            break;
        }
        assert!(t0.elapsed() < Duration::from_secs(60));
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        subjects(&app, "/x/sparql").await,
        ["urn:a", "urn:b", "urn:c"]
    );
    let (r, _) = get(&app, "/$/datasets/x").await;
    let dev_id = st
        .get("ds")
        .unwrap()
        .store
        .branch_id_of("dev")
        .unwrap()
        .to_string();
    assert_eq!(r.json()["forkedFrom"]["id"], dev_id.as_str());
    assert_eq!(r.json()["forkedFrom"]["seq"], 3);
}

/// A10: the target's write-time validation refuses a merge, and a dry run reports it.
#[cfg(feature = "shacl")]
#[tokio::test]
async fn a10_validation_refuses_a_merge_and_a_dry_run_reports_it() {
    let dir = tempfile::tempdir().unwrap();
    let (_st, app) = setup(dir.path()).await;
    // dev starts before main gets its guard, so dev has none
    json_req(
        &app,
        "POST",
        "/api/v1/datasets/ds/branches",
        json!({ "name": "dev" }),
    )
    .await;
    let shapes = "@prefix sh: <http://www.w3.org/ns/shacl#> .
<urn:PersonShape> a sh:NodeShape ; sh:targetClass <urn:Person> ;
  sh:property [ sh:path <urn:name> ; sh:minCount 1 ; sh:maxCount 1 ] .";
    let (r, _) = json_req(
        &app,
        "PUT",
        "/api/v1/datasets/ds/settings/validation",
        json!({ "mode": "reject", "shapes": { "inline": shapes } }),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let (r, _) = update(&app, "ds@dev", "INSERT DATA { <urn:p1> a <urn:Person> }").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let head = |app: Router| async move {
        get(&app, "/api/v1/datasets/ds/commits?limit=1")
            .await
            .0
            .json()["head"]
            .clone()
    };
    let before = head(app.clone()).await;
    let (r, _) = json_req(
        &app,
        "POST",
        "/api/v1/datasets/ds/merge",
        json!({ "source": "dev" }),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.text());
    assert_eq!(head(app.clone()).await, before, "nothing is committed");
    let (r, _) = json_req(
        &app,
        "POST",
        "/api/v1/datasets/ds/merge",
        json!({ "source": "dev", "dryRun": true }),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let p = r.json();
    assert_eq!(p["dryRun"], true);
    assert_eq!(p["outcome"], "rejected", "{p:#}");
    assert_eq!(p["merge"]["fastForward"], true);
    assert_eq!(head(app.clone()).await, before);
}

#[tokio::test]
async fn the_commit_graph_of_every_branch_in_pages() {
    let dir = tempfile::tempdir().unwrap();
    let (_st, app) = setup(dir.path()).await;
    json_req(
        &app,
        "POST",
        "/api/v1/datasets/ds/branches",
        json!({ "name": "dev" }),
    )
    .await;
    update(&app, "ds@dev", "INSERT DATA { <urn:c> <urn:p> 1 }").await;
    json_req(
        &app,
        "POST",
        "/api/v1/datasets/ds/branches",
        json!({ "name": "fix", "from": "dev" }),
    )
    .await;
    update(&app, "ds@fix", "INSERT DATA { <urn:x> <urn:p> 1 }").await;
    update(&app, "ds", "INSERT DATA { <urn:d> <urn:p> 1 }").await;
    let (r, _) = json_req(
        &app,
        "POST",
        "/api/v1/datasets/ds/merge",
        json!({ "source": "dev" }),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());

    let (r, _) = get(&app, "/api/v1/datasets/ds/commit-graph").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let g = r.json();
    let names: Vec<&str> = g["branches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["main", "dev", "fix"]);
    let fix = &g["branches"][2];
    assert_eq!(fix["upstream"], "dev");
    assert_eq!(fix["from"]["branch"], "dev");
    assert_eq!(fix["from"]["seq"], 3);
    assert_eq!(fix["head"], 4);
    assert_eq!(g["branches"][0]["from"], J::Null);
    let commits = g["commits"].as_array().unwrap();
    // main 0–4 (4 is the merge), dev 3, fix 4
    assert_eq!(commits.len(), 7, "{g:#}");
    let merge = commits
        .iter()
        .find(|c| c["kind"] == "merge")
        .expect("the merge commit");
    assert_eq!(merge["branch"], "main");
    assert_eq!(merge["mergedFrom"]["branch"], "dev");
    assert_eq!(merge["parents"].as_array().unwrap().len(), 2);
    assert_eq!(merge["parents"][1], merge["mergedFrom"]);
    let fork = commits
        .iter()
        .find(|c| c["branch"] == "fix")
        .expect("fix's commit");
    assert_eq!(fork["parents"][0]["branch"], "dev");
    assert_eq!(fork["parents"][0]["seq"], 3);
    assert_eq!(fork["reconstructable"], true);
    assert_eq!(g["next"], J::Null);

    // pages of three follow `next`, and give the same commits in the same order
    let mut seen = Vec::new();
    let mut url = "/api/v1/datasets/ds/commit-graph?limit=3".to_string();
    for _ in 0..5 {
        let (r, _) = get(&app, &url).await;
        assert_eq!(r.status, StatusCode::OK, "{url}: {}", r.text());
        let p = r.json();
        for c in p["commits"].as_array().unwrap() {
            seen.push((c["branch"].clone(), c["seq"].clone()));
        }
        match p["next"].as_str() {
            Some(n) => url = n.to_string(),
            None => break,
        }
    }
    let all: Vec<_> = commits
        .iter()
        .map(|c| (c["branch"].clone(), c["seq"].clone()))
        .collect();
    assert_eq!(seen, all);

    // some branches only
    let (r, _) = get(
        &app,
        "/api/v1/datasets/ds/commit-graph?branches=dev,fix&limit=1",
    )
    .await;
    let p = r.json();
    assert_eq!(p["branches"].as_array().unwrap().len(), 2);
    assert!(
        p["next"].as_str().unwrap().contains("branches=dev,fix"),
        "{p:#}"
    );
    let (r, _) = get(&app, "/api/v1/datasets/ds/commit-graph?branches=nope").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
    assert_eq!(r.json()["code"], "no-such-branch");
    let (r, _) = get(&app, "/api/v1/datasets/ds/commit-graph?before=x").await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let (r, _) = get(&app, "/api/v1/datasets/ds/commit-graph?limit=0").await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
}

/// The `(added, removed)` of the group of a `group=class` diff with this subject class,
/// predicate and object.
fn class_group(d: &J, s: &str, p: &str, o: J) -> Option<(u64, u64)> {
    d["groups"].as_array().unwrap().iter().find_map(|g| {
        (g["subjectClass"] == s && g["predicate"] == p && g["object"] == o)
            .then(|| (g["added"].as_u64().unwrap(), g["removed"].as_u64().unwrap()))
    })
}

#[tokio::test]
async fn grouped_diffs_read_classes_on_each_branch() {
    const TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
    const INT: &str = "http://www.w3.org/2001/XMLSchema#integer";
    let dir = tempfile::tempdir().unwrap();
    let (_st, app) = setup(dir.path()).await;
    update(&app, "ds", "INSERT DATA { <urn:a> a <urn:A> }").await;
    json_req(
        &app,
        "POST",
        "/api/v1/datasets/ds/branches",
        json!({ "name": "dev" }),
    )
    .await;
    update(&app, "ds@dev", "DELETE DATA { <urn:a> <urn:age> 30 }").await;
    // dev's own commit: the removed quad's class comes from the state dev shares with main
    let (r, _) = get(&app, "/api/v1/datasets/ds/diff?branch=dev&group=class").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let d = r.json();
    assert_eq!(d["removed"], 1, "{d}");
    assert_eq!(
        class_group(&d, "urn:A", "urn:age", json!({ "literal": INT })),
        Some((0, 1)),
        "{d}"
    );
    update(&app, "ds", "INSERT DATA { <urn:x> a <urn:Main> }").await;
    update(
        &app,
        "ds@dev",
        "INSERT DATA { <urn:x> a <urn:Dev> . <urn:x> <urn:q> <urn:o> }",
    )
    .await;
    // across branches, each side's classes are read on its own branch
    let (r, _) = get(
        &app,
        "/api/v1/datasets/ds/diff?fromBranch=main&toBranch=dev&group=class",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let d = r.json();
    assert_eq!(
        (d["added"].as_u64(), d["removed"].as_u64()),
        (Some(2), Some(2)),
        "{d}"
    );
    assert_eq!(
        class_group(&d, "urn:Dev", "urn:q", json!({ "iri": true })),
        Some((1, 0)),
        "{d}"
    );
    assert_eq!(
        class_group(&d, "urn:Dev", TYPE, json!({ "class": "urn:Dev" })),
        Some((1, 0)),
        "{d}"
    );
    assert_eq!(
        class_group(&d, "urn:Main", TYPE, json!({ "class": "urn:Main" })),
        Some((0, 1)),
        "{d}"
    );
    assert_eq!(
        class_group(&d, "urn:A", "urn:age", json!({ "literal": INT })),
        Some((0, 1)),
        "{d}"
    );
    // a branch that does not exist is 404, as for any diff
    let (r, _) = get(
        &app,
        "/api/v1/datasets/ds/diff?fromBranch=main&toBranch=nope&group=class",
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
}

/// A gate status assembled after its deadline or cancel is no answer, even when it
/// requires no suite or every read finished, so a stop is never answered as a status
/// (C31).
#[test]
fn a_gate_status_after_its_stop_is_an_error() {
    let store = sparkles::store::Store::in_memory(StoreOptions::default());
    let past = Some(std::time::Instant::now());
    let r = crate::branches::gate_json_of("main", &store, &[], past, None);
    assert!(matches!(r, Err(sparkles::Error::Timeout)), "{r:?}");
    let cancel = std::sync::atomic::AtomicBool::new(true);
    let r = crate::branches::gate_json_of("main", &store, &[], None, Some(&cancel));
    assert!(matches!(r, Err(sparkles::Error::Cancelled)), "{r:?}");
    let r = crate::branches::gate_json_of("main", &store, &[], None, None);
    assert!(r.is_ok(), "{r:?}");
}

/// A run-history page whose deadline passes, or whose client leaves, after the
/// page's body is prepared is refused: the stop is checked after the body exists.
#[tokio::test]
async fn a_run_history_page_prepared_past_its_stop_is_an_error() {
    const SUITE: &str = "urn:example:release";
    const CHECK: &str = "urn:example:release#no-bad";
    let dir = tempfile::tempdir().unwrap();
    let st = Arc::new(
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(3)).unwrap(),
    );
    st.create("ds", DbType::Persistent).unwrap();
    let app = router(st.clone());
    let (r, _) = update(
        &app,
        "ds",
        &format!(
            "PREFIX chk: <urn:x-sparkles:checks#>
             INSERT DATA {{ <urn:a> <urn:p> <urn:o> .
               GRAPH <{SUITE}> {{
                 <{SUITE}> a chk:Suite ; chk:check <{CHECK}> .
                 <{CHECK}> a chk:QueryCheck ; chk:query \"SELECT ?s WHERE {{ ?s a <urn:Bad> }}\" .
               }} }}"
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let (r, _) = json_req(
        &app,
        "PATCH",
        "/api/v1/datasets/ds/branches/main",
        json!({"protected": true}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let (r, _) = json_req(
        &app,
        "PUT",
        "/api/v1/datasets/ds/branches/main/gate",
        json!({"suites": [SUITE]}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let (r, _) = json_req(
        &app,
        "POST",
        "/api/v1/datasets/ds/branches",
        json!({"name": "dev"}),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let (r, _) = update(&app, "ds@dev", "INSERT DATA { <urn:x> <urn:p> <urn:y> }").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let (r, _) = json_req(
        &app,
        "POST",
        "/api/v1/datasets/ds/merge",
        json!({"source": "dev"}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    // the same page, answered, interrupted by its deadline and by its client
    type Hook = Arc<
        dyn Fn(&[u8], Option<std::time::Instant>, &std::sync::atomic::AtomicBool) + Send + Sync,
    >;
    let page = |hook: Option<Hook>| {
        let app = app.clone();
        async move {
            let probe = crate::algo::probe::Probe {
                runs_page_ready: hook,
                ..Default::default()
            };
            crate::algo::probe::CURRENT
                .scope(
                    probe,
                    get(&app, "/api/v1/datasets/ds/branches/main/gate/runs"),
                )
                .await
                .0
        }
    };
    let r = page(None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["runs"].as_array().unwrap().len(), 1);
    assert_eq!(r.json()["runs"][0]["suite"], SUITE);
    let seen = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let s = seen.clone();
    let r = page(Some(Arc::new(
        move |body: &[u8],
              deadline: Option<std::time::Instant>,
              _: &std::sync::atomic::AtomicBool| {
            // the body is whole when the hook runs
            let j: J = serde_json::from_slice(body).unwrap();
            assert_eq!(j["runs"][0]["suite"], SUITE);
            s.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let d = deadline.expect("the page has a deadline");
            while std::time::Instant::now() < d {
                std::thread::sleep(d.saturating_duration_since(std::time::Instant::now()));
            }
        },
    )))
    .await;
    assert_eq!(r.status, StatusCode::REQUEST_TIMEOUT, "{}", r.text());
    let s = seen.clone();
    let r = page(Some(Arc::new(
        move |_: &[u8], _: Option<std::time::Instant>, cancel: &std::sync::atomic::AtomicBool| {
            s.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        },
    )))
    .await;
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE, "{}", r.text());
    assert_eq!(seen.load(std::sync::atomic::Ordering::Relaxed), 2);
    let r = page(None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.content_type, "application/json");
}

#[cfg(feature = "reasoning")]
#[tokio::test]
async fn merge_entailment_preview_refuses_a_replaced_source_at_the_same_head() {
    let dir = tempfile::tempdir().unwrap();
    let (st, app) = setup(dir.path()).await;
    let ds = st.get("ds").unwrap();
    for name in ["dev", "replacement"] {
        ds.store.create_branch(name, &Default::default()).unwrap();
        let (r, _) = update(
            &app,
            &format!("ds@{name}"),
            &format!("INSERT DATA {{ <urn:{name}> <urn:p> 1 }}"),
        )
        .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    }
    ds.store.set_failpoint(
        "entailment-preview-planned",
        Some(Arc::new(|store| {
            store.rename_branch("dev", "previous").unwrap();
            store.rename_branch("replacement", "dev").unwrap();
        })),
    );
    let (r, _) = json_req(&app,"POST","/api/v1/datasets/ds/merge",json!({"source": "dev", "target": "main", "entailments": true, "profile": "rdfs-simple", "dryRun": true})).await;
    ds.store.set_failpoint("entailment-preview-planned", None);
    assert_eq!(r.status, StatusCode::PRECONDITION_FAILED, "{}", r.text());
    assert_eq!(ds.store.snapshot().commit, 2);
}

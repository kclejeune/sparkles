//! Write previews (dry runs) over HTTP: updates, Graph Store writes and uploads report
//! the receipt the write gets, with its status, and write nothing.

use super::*;
use crate::sparql::UPDATE_PREVIEW;
use axum::body::Body;
use axum::extract::Request;
use sparkles::store::StoreOptions;
use std::collections::BTreeMap;
use tower::ServiceExt;

struct Server {
    _dir: tempfile::TempDir,
    state: Arc<AppState>,
    app: Router,
}

struct Resp {
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
}

impl Resp {
    fn json(&self) -> J {
        serde_json::from_slice(&self.body)
            .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&self.body)))
    }
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
    fn header(&self, n: &str) -> Option<String> {
        self.headers.get(n).map(|v| v.to_str().unwrap().to_string())
    }
}

async fn call(app: &Router, method: &str, uri: &str, headers: &[(&str, &str)], body: &str) -> Resp {
    let mut req = Request::builder().method(method).uri(uri);
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let res = app
        .clone()
        .oneshot(req.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let (status, headers) = (res.status(), res.headers().clone());
    let body = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap()
        .to_vec();
    Resp {
        status,
        headers,
        body,
    }
}

const UPDATE: &str = "application/sparql-update";
const NQ: &str = "application/n-quads";
const TTL: &str = "text/turtle";

/// A persistent dataset `d` holding a quad in the default graph and one in `urn:g`.
fn server_with(opts: StoreOptions) -> Server {
    server_with_load_dir(opts, None)
}

fn server_with_load_dir(opts: StoreOptions, load_dir: Option<&std::path::Path>) -> Server {
    let dir = tempfile::tempdir().unwrap();
    let mut state = AppState::new(dir.path(), opts, Duration::from_secs(30)).unwrap();
    if let Some(path) = load_dir {
        state.file_loads = sparkles::sparql::FileLoads::under(path).unwrap();
    }
    let state = Arc::new(state);
    state.attach("d", DbType::Persistent, None).unwrap();
    state
        .get("d")
        .unwrap()
        .store
        .load(&[sparkles::io::Source::from_bytes(
            b"<urn:a> <urn:p> \"1\" .\n<urn:b> <urn:p> \"2\" <urn:g> .\n".to_vec(),
            sparkles::io::RdfFormat::NQuads,
            None,
        )])
        .unwrap();
    let app = router(state.clone());
    Server {
        _dir: dir,
        state,
        app,
    }
}

fn server() -> Server {
    server_with(StoreOptions::default())
}

impl Server {
    fn ds(&self) -> Arc<Dataset> {
        self.state.get("d").unwrap()
    }
    fn head(&self) -> u64 {
        self.ds().store.head_commit().seq
    }
    /// Every file of the dataset's directory with its bytes, once the change log's
    /// background writer has written what earlier commits queued.
    fn files(&self) -> BTreeMap<String, Vec<u8>> {
        self.ds().store.flush_change_log().unwrap();
        let root = self.ds().store.root().unwrap().to_path_buf();
        let mut out = BTreeMap::new();
        let mut stack = vec![root.clone()];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d).unwrap() {
                let p = e.unwrap().path();
                if p.is_dir() {
                    stack.push(p);
                } else {
                    let rel = p
                        .strip_prefix(&root)
                        .unwrap()
                        .to_string_lossy()
                        .into_owned();
                    out.insert(rel, std::fs::read(&p).unwrap());
                }
            }
        }
        out
    }
}

/// A commit without the members only a real commit has.
fn bare(mut c: J) -> J {
    if let Some(m) = c.as_object_mut() {
        m.remove("timestamp");
        m.remove("digest");
    }
    c
}

/// A dry run of a write and then the write itself: the preview's commit equals the
/// receipt's, the per-graph counts add up to it, and the dry run changed no file.
async fn preview_then_write(
    s: &Server,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (J, J) {
    let before = s.files();
    let head = s.head();
    let sep = if path.contains('?') { '&' } else { '?' };
    let p = call(
        &s.app,
        method,
        &format!("{path}{sep}dryRun=true&changes=100"),
        headers,
        body,
    )
    .await;
    assert_eq!(p.status, StatusCode::OK, "{}", p.text());
    assert_eq!(p.header("sparkles-dry-run").as_deref(), Some("true"));
    assert_eq!(p.header("sparkles-commit"), Some(head.to_string()));
    assert_eq!(s.head(), head);
    assert_eq!(s.files(), before, "{method} {path}");
    let p = p.json();
    assert_eq!(
        (&p["dryRun"], &p["committed"]),
        (&json!(true), &json!(false))
    );
    let r = call(
        &s.app,
        method,
        &format!("{path}{sep}receipt=true"),
        headers,
        body,
    )
    .await;
    assert!(r.status.is_success(), "{}", r.text());
    let r = r.json();
    assert_eq!(p["wouldCommit"], r["committed"]);
    assert_eq!(
        bare(p["commit"].clone()),
        bare(r["commit"].clone()),
        "{p} {r}"
    );
    if r["committed"] == json!(true) {
        let sum = |k: &str| -> u64 {
            p["graphs"]
                .as_array()
                .unwrap()
                .iter()
                .map(|g| g[k].as_u64().unwrap())
                .sum()
        };
        assert_eq!(json!(sum("inserted")), r["commit"]["inserted"]);
        assert_eq!(json!(sum("deleted")), r["commit"]["deleted"]);
        if r["commit"]["exact"] == json!(true) {
            assert_eq!(
                p["changes"]["total"].as_u64().unwrap(),
                sum("inserted") + sum("deleted")
            );
        }
    }
    (p, r)
}

/// A small deterministic random source.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }
}

fn random_update(r: &mut Rng, n: usize) -> String {
    let mut ops = Vec::new();
    for _ in 0..1 + r.below(3) {
        let s = r.below(4);
        let o = r.below(4);
        let g = r.below(3);
        let quad = if g == 0 {
            format!("<urn:s{s}> <urn:p> \"{o}\"")
        } else {
            format!("GRAPH <urn:g{g}> {{ <urn:s{s}> <urn:p> \"{o}\" }}")
        };
        ops.push(match r.below(6) {
            0 | 1 => format!(
                "INSERT DATA {{ {quad} . <urn:new{n}> <urn:q> _:x{} }}",
                ops.len()
            ),
            2 => format!("DELETE DATA {{ {quad} }}"),
            3 => format!("DELETE WHERE {{ <urn:s{s}> ?p ?o }}"),
            4 => format!("CLEAR SILENT GRAPH <urn:g{g}>"),
            _ => "INSERT { GRAPH <urn:copy> { ?s ?p ?o } } WHERE { ?s <urn:p> ?o }".into(),
        });
    }
    ops.join(" ;\n")
}

#[tokio::test]
async fn update_previews_equal_receipts() {
    let s = server();
    let mut r = Rng(0x5eed_1234_abcd_0001);
    let mut committed = 0;
    for i in 0..60 {
        let u = random_update(&mut r, i);
        let (_, rec) =
            preview_then_write(&s, "POST", "/d/update", &[("content-type", UPDATE)], &u).await;
        committed += (rec["committed"] == json!(true)) as usize;
    }
    assert!(committed > 30, "{committed}");
    // the change feed has nothing a dry run made
    let head = s.head();
    let p = call(
        &s.app,
        "POST",
        "/d/update?dryRun",
        &[("content-type", UPDATE)],
        "INSERT DATA { <urn:z> <urn:p> 1 }",
    )
    .await;
    assert_eq!(p.status, StatusCode::OK);
    let c = call(
        &s.app,
        "GET",
        &format!("/api/v1/datasets/d/change-feed?after={head}"),
        &[],
        "",
    )
    .await;
    assert_eq!(c.json()["commits"], json!([]), "{}", c.text());
}

#[tokio::test]
async fn the_preview_document() {
    let s = server();
    let head = s.head();
    let p = call(
        &s.app,
        "POST",
        "/d/update?dryRun=true&changes=10",
        &[
            ("content-type", UPDATE),
            ("sparkles-commit-message", "fix the values"),
        ],
        "DELETE DATA { <urn:a> <urn:p> \"1\" } ; INSERT DATA { <urn:a> <urn:p> \"2\" . GRAPH <urn:g9> { <urn:b> <urn:p> \"3\" } }",
    )
    .await;
    assert_eq!(p.status, StatusCode::OK);
    assert_eq!(
        p.header("sparkles-dry-run-outcome").as_deref(),
        Some("commit")
    );
    let j = p.json();
    assert_eq!(j["outcome"], "commit");
    assert_eq!(j["head"], head);
    assert_eq!(j["wouldCommit"], true);
    let c = &j["commit"];
    assert_eq!(
        (
            &c["seq"],
            &c["parent"],
            &c["kind"],
            &c["inserted"],
            &c["deleted"],
            &c["message"]
        ),
        (
            &json!(head + 1),
            &json!(head),
            &json!("update"),
            &json!(2),
            &json!(1),
            &json!("fix the values")
        )
    );
    assert!(c.get("timestamp").is_none());
    assert_eq!(
        j["graphs"],
        json!([
            { "graph": null, "inserted": 1, "deleted": 1 },
            { "graph": "urn:g9", "inserted": 1, "deleted": 0 },
        ])
    );
    let ch = &j["changes"];
    assert_eq!((&ch["total"], &ch["truncated"]), (&json!(3), &json!(false)));
    assert_eq!(ch["quads"][0]["op"], "-");
    assert_eq!(ch["quads"][0]["object"], "\"1\"");
    assert_eq!(j["storage"]["status"], "fits");
    assert!(j.get("validation").is_none() && j.get("precondition").is_none());
    // a write without net effect
    let p = call(
        &s.app,
        "POST",
        "/d/update?dryRun=true",
        &[("content-type", UPDATE)],
        "INSERT DATA { <urn:a> <urn:p> \"1\" }",
    )
    .await;
    let j = p.json();
    assert_eq!(
        (&j["outcome"], &j["wouldCommit"]),
        (&json!("no-change"), &json!(false))
    );
    assert_eq!(j["commit"]["seq"], head);
    assert_eq!(j["graphs"], json!([]));
    assert_eq!(s.head(), head);
}

#[tokio::test]
async fn flags_and_their_errors() {
    let s = server();
    let head = s.head();
    let ins = "INSERT DATA { <urn:x> <urn:p> 1 }";
    // the form, the header, and an empty value
    let form = format!("update={}&dryRun=true", urlencode(ins));
    for (uri, headers, body) in [
        (
            "/d/update",
            vec![("content-type", "application/x-www-form-urlencoded")],
            form.as_str(),
        ),
        (
            "/d/update",
            vec![("content-type", UPDATE), ("sparkles-dry-run", "true")],
            ins,
        ),
        ("/d/update?dryRun", vec![("content-type", UPDATE)], ins),
        ("/d?dryRun=1", vec![("content-type", UPDATE)], ins),
    ] {
        let r = call(&s.app, "POST", uri, &headers, body).await;
        assert_eq!(r.status, StatusCode::OK, "{uri}: {}", r.text());
        assert_eq!(r.json()["dryRun"], true, "{uri}");
        assert!(r.header("accept-post").is_none());
    }
    // a misspelt flag never writes
    for (uri, headers) in [
        ("/d/update?dryRun=ture", vec![("content-type", UPDATE)]),
        (
            "/d/update",
            vec![("content-type", UPDATE), ("sparkles-dry-run", "yes please")],
        ),
        (
            "/d/update?dryRun=true&changes=10001",
            vec![("content-type", UPDATE)],
        ),
        (
            "/d/update?dryRun=true&changes=2",
            vec![
                ("content-type", UPDATE),
                ("accept", "application/rdf-patch"),
            ],
        ),
    ] {
        let r = call(&s.app, "POST", uri, &headers, ins).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{uri}: {}", r.text());
    }
    // dryRun=false is an ordinary write
    let r = call(
        &s.app,
        "POST",
        "/d/update?dryRun=false",
        &[("content-type", UPDATE)],
        ins,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.header("sparkles-dry-run").is_none());
    assert_eq!(s.head(), head + 1);
}

fn urlencode(s: &str) -> String {
    form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

fn preview_body(update: &str) -> String {
    json!({ "previewUpdate": update })
        .to_string()
        .replace('&', r"\u0026")
}

const PREVIEW_INSERT: &str = r#"PREFIX ex: <urn:ex:>
INSERT DATA {
    <urn:preview> ex:value "Grüße \"quoted\" \\path &update=INSERT&query=ASK"
}"#;

async fn preview_insert_visible(app: &Router, branch: &str) -> bool {
    let query = urlencode("ASK { <urn:preview> <urn:ex:value> ?value }");
    let r = call(
        app,
        "GET",
        &format!("/d/query?branch={branch}&query={query}"),
        &[("accept", "application/sparql-results+json")],
        "",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    r.json()["boolean"].as_bool().unwrap()
}

// Literal media type and wire fields keep these fixtures runnable against the
// preview-only server, before it learns about reviewed writes.
const APPLY: &str = "application/vnd.sparkles.update-apply+json";

#[derive(Clone, Copy)]
struct Review {
    owner: uuid::Uuid,
    branch: uuid::Uuid,
    head: u64,
}

impl Review {
    fn of(ds: &Dataset) -> Self {
        Self {
            owner: ds.store.owner_dataset_id(),
            branch: ds.store.branch_id(),
            head: ds.store.head_commit().seq,
        }
    }

    fn tag(self) -> String {
        format!("W/\"{}:{}:ttl\"", self.branch, self.head)
    }

    fn envelope(self, text: &str) -> String {
        json!({ "applyUpdate": text, "datasetId": self.owner })
            .to_string()
            .replace('&', r"\u0026")
    }

    async fn apply(self, app: &Router, target: &str, text: &str) -> Resp {
        call(
            app,
            "POST",
            &format!("/{target}/update?receipt=true"),
            &[("content-type", APPLY), ("if-match", &self.tag())],
            &self.envelope(text),
        )
        .await
    }

    async fn upload(self, app: &Router, target: &str) -> Resp {
        let rows: String = (0..12)
            .map(|i| format!("<urn:upload{i}> <urn:p> \"row{i}\" .\n"))
            .collect();
        let body = format!(
            "--part\r\nContent-Disposition: form-data; name=\"file\"; filename=\"review.nt\"\r\nContent-Type: application/n-triples\r\n\r\n{rows}\r\n--part--\r\n"
        );
        call(
            app,
            "POST",
            &format!("/{target}/upload?receipt=true"),
            &[
                ("content-type", "multipart/form-data; boundary=part"),
                ("if-match", &self.tag()),
            ],
            &body,
        )
        .await
    }

    async fn turtle(self, app: &Router, turtle: &str) -> Resp {
        let body = format!(
            "--part\r\nContent-Disposition: form-data; name=\"file\"; filename=\"review.ttl\"\r\nContent-Type: text/turtle\r\n\r\n{turtle}\r\n--part--\r\n"
        );
        call(
            app,
            "POST",
            "/d@review/upload?receipt=true",
            &[
                ("content-type", "multipart/form-data; boundary=part"),
                ("if-match", &self.tag()),
            ],
            &body,
        )
        .await
    }

    fn receipt(self, r: &Resp, committed: bool) {
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        assert_eq!(
            r.header("content-type").as_deref(),
            Some("application/x-sparkles+json")
        );
        let doc = r.json();
        assert_eq!(doc["dataset"], "d");
        assert_eq!(doc["datasetId"], self.owner.to_string());
        assert_eq!(doc["branch"], "review");
        assert_eq!(doc["committed"], committed);
        let seq = self.head + u64::from(committed);
        assert_eq!(doc["commit"]["seq"], seq);
        if committed {
            assert_eq!(doc["commit"]["parent"], self.head);
        }
        assert_eq!(r.header("sparkles-commit"), Some(seq.to_string()));
        assert_eq!(
            r.header("sparkles-dataset-id"),
            Some(self.owner.to_string())
        );
        assert_eq!(r.header("sparkles-branch").as_deref(), Some("review"));
        assert_eq!(
            r.header("sparkles-branch-id"),
            Some(self.branch.to_string())
        );
        assert!(r.header("sparkles-dry-run").is_none());
        assert!(r.header("accept-post").is_none());
    }
}

async fn create_review(s: &Server) -> Arc<Dataset> {
    let r = call(
        &s.app,
        "POST",
        "/api/v1/datasets/d/branches",
        &[("content-type", "application/json")],
        r#"{"name":"review"}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let ds = s.state.branch_dataset(&s.ds(), "review").unwrap();
    assert_eq!(r.json()["id"], ds.store.branch_id().to_string());
    assert_ne!(ds.store.branch_id(), s.ds().store.branch_id());
    assert_eq!(ds.store.head_commit().seq, s.head());
    ds
}

async fn review_preview(s: &Server, review: Review) -> Resp {
    let r = call(
        &s.app,
        "POST",
        "/d@review/update?changes=20",
        &[
            ("content-type", UPDATE_PREVIEW),
            ("accept", "application/json"),
        ],
        &preview_body(PREVIEW_INSERT),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.header("sparkles-dry-run").as_deref(), Some("true"));
    assert_eq!(
        r.header("sparkles-dry-run-outcome").as_deref(),
        Some("commit")
    );
    assert_eq!(
        r.header("sparkles-dataset-id"),
        Some(review.owner.to_string())
    );
    assert_eq!(
        r.header("sparkles-branch-id"),
        Some(review.branch.to_string())
    );
    assert_eq!(r.header("sparkles-branch").as_deref(), Some("review"));
    assert_eq!(r.header("sparkles-commit"), Some(review.head.to_string()));
    let doc = r.json();
    assert_eq!(doc["dataset"], "d");
    assert_eq!(doc["datasetId"], review.owner.to_string());
    assert_eq!(doc["head"], review.head);
    assert_eq!(doc["committed"], false);
    assert_eq!(doc["wouldCommit"], true);
    assert_eq!(doc["changes"]["total"], 1);
    assert_eq!(doc["commit"]["inserted"], 1);
    assert!(!preview_insert_visible(&s.app, "review").await);
    assert!(!preview_insert_visible(&s.app, "main").await);
    r
}

fn stale(r: Resp) {
    assert_eq!(r.status, StatusCode::PRECONDITION_FAILED, "{}", r.text());
    let doc = r.json();
    assert_eq!(doc["code"], "precondition-failed");
    assert!(doc.get("commit").is_none() && doc.get("committed").is_none());
    assert!(r.header("sparkles-dry-run").is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reviewed_apply_and_multipart_commit_only_on_the_selected_branch() {
    for bulk in [false, true] {
        let s = server_with(StoreOptions {
            bulk_threshold: if bulk { 0 } else { 1_000_000 },
            ..Default::default()
        });
        let ds = create_review(&s).await;
        let review = Review::of(&ds);
        let preview = review_preview(&s, review).await;
        assert_eq!(ds.store.head_commit().seq, review.head);
        let list = call(&s.app, "GET", "/api/v1/datasets/d/branches", &[], "")
            .await
            .json();
        assert_eq!(list["datasetId"], review.owner.to_string());
        let row = list["branches"]
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["name"] == "review")
            .unwrap();
        assert_eq!(row["id"], review.branch.to_string());
        assert_eq!(row["head"], review.head);

        // An inherited head still belongs to the serving branch for If-Match.
        let noop = review
            .apply(&s.app, "d@review", "DELETE DATA { <urn:absent> <urn:p> 1 }")
            .await;
        review.receipt(&noop, false);
        let applied = review.apply(&s.app, "d@review", PREVIEW_INSERT).await;
        review.receipt(&applied, true);
        assert_eq!(preview.header("accept-post").as_deref(), Some(APPLY));
        assert_eq!(list["uploadBranchIfMatch"], true);
        assert!(preview_insert_visible(&s.app, "review").await);
        stale(review.apply(&s.app, "d@review", PREVIEW_INSERT).await);
        stale(review.upload(&s.app, "d@review").await);

        let next = Review::of(&ds);
        let uploaded = next.upload(&s.app, "d@review").await;
        next.receipt(&uploaded, true);
        assert_eq!(uploaded.json()["commit"]["bulk"], bulk);
        assert_eq!(uploaded.json()["count"], 12);
        let mut data = Vec::new();
        ds.store.dump_nquads(&mut data).unwrap();
        assert!(String::from_utf8(data).unwrap().contains("<urn:upload11>"));
        stale(next.upload(&s.app, "d@review").await);
        assert_eq!(ds.store.head_commit().seq, next.head + 1);
        assert_eq!(ds.store.snapshot().len(), 15);
        assert_eq!(s.head(), review.head);
        assert_eq!(s.ds().store.snapshot().len(), 2);
        assert!(!preview_insert_visible(&s.app, "main").await);
    }
}

#[tokio::test]
async fn reviewed_writes_refuse_replacement_stale_head_and_stripped_branch() {
    for replace in [true, false] {
        let s = server();
        let review = Review::of(create_review(&s).await.as_ref());
        review_preview(&s, review).await;
        let list = call(&s.app, "GET", "/api/v1/datasets/d/branches", &[], "")
            .await
            .json();
        assert!(
            list["branches"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["name"] == "review"
                    && row["id"] == review.branch.to_string()
                    && row["head"] == review.head)
        );
        let current = if replace {
            let r = call(
                &s.app,
                "DELETE",
                "/api/v1/datasets/d/branches/review?force=true",
                &[],
                "",
            )
            .await;
            assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text());
            for r in [
                review.apply(&s.app, "d@review", PREVIEW_INSERT).await,
                review.upload(&s.app, "d@review").await,
            ] {
                assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
                assert_eq!(r.json()["code"], "no-such-branch");
                assert!(r.json().get("commit").is_none());
            }
            let ds = create_review(&s).await;
            assert_ne!(ds.store.branch_id(), review.branch);
            assert_eq!(ds.store.head_commit().seq, review.head);
            ds
        } else {
            let r = call(
                &s.app,
                "POST",
                "/d@review/update",
                &[("content-type", UPDATE)],
                "INSERT DATA { <urn:intervening> <urn:p> 1 }",
            )
            .await;
            assert_eq!(r.status, StatusCode::OK, "{}", r.text());
            let ds = s.state.branch_dataset(&s.ds(), "review").unwrap();
            assert_eq!(ds.store.branch_id(), review.branch);
            assert_eq!(ds.store.head_commit().seq, review.head + 1);
            ds
        };
        let head = current.store.head_commit().seq;
        for target in ["d@review", "d"] {
            stale(review.apply(&s.app, target, PREVIEW_INSERT).await);
            stale(review.upload(&s.app, target).await);
        }
        let wrong_owner = Review {
            owner: review.branch,
            ..Review::of(&current)
        };
        stale(wrong_owner.apply(&s.app, "d@review", PREVIEW_INSERT).await);
        assert_eq!(current.store.head_commit().seq, head);
        assert_eq!(current.store.snapshot().len(), if replace { 2 } else { 3 });
        let mut data = Vec::new();
        current.store.dump_nquads(&mut data).unwrap();
        assert_eq!(
            String::from_utf8(data)
                .unwrap()
                .contains("<urn:intervening>"),
            !replace
        );
        assert_eq!(s.head(), review.head);
        assert_eq!(s.ds().store.snapshot().len(), 2);
        for (name, after) in [("review", head), ("main", review.head)] {
            assert!(!preview_insert_visible(&s.app, name).await);
            let changes = call(
                &s.app,
                "GET",
                &format!("/api/v1/datasets/d/change-feed?branch={name}&after={after}"),
                &[],
                "",
            )
            .await;
            assert_eq!(changes.status, StatusCode::OK, "{}", changes.text());
            assert_eq!(changes.json()["commits"], json!([]));
        }
    }
}

#[tokio::test]
async fn reviewed_apply_rejects_malformed_or_ambiguous_requests() {
    let s = server();
    let review = Review::of(&s.ds());
    let tag = review.tag();
    let owner = review.owner;
    let body = review.envelope(PREVIEW_INSERT);
    let ct = ("content-type", APPLY);
    let cond = ("if-match", tag.as_str());
    for fields in [
        vec![ct],
        vec![ct, cond, cond],
        vec![ct, cond, ("if-none-match", "*")],
        vec![ct, cond, ("sparkles-dry-run", "false")],
        vec![ct, cond, ("sparkles-dry-run", "true")],
        vec![
            ct,
            cond,
            ("accept-datetime", "Wed, 30 Sep 2026 14:03:11 GMT"),
        ],
        vec![ct, cond, ("sparkles-at", "commit:1")],
    ] {
        let r = call(&s.app, "POST", "/d/update", &fields, &body).await;
        assert_eq!(
            r.status,
            StatusCode::BAD_REQUEST,
            "{fields:?}: {}",
            r.text()
        );
    }
    for bad in [
        "*".to_string(),
        String::new(),
        "garbage".into(),
        format!("{tag}, {tag}"),
        format!("{tag}, bad"),
        format!("W/\"{owner}:18446744073709551616:ttl\""),
        format!("W/\"{owner}:01:ttl\""),
        format!("W/\"{owner}:+1:ttl\""),
        tag.replace(":ttl", ":nt"),
        tag[2..].to_string(),
        format!("W/\"{}:1:ttl\"", owner.simple()),
    ] {
        let r = call(
            &s.app,
            "POST",
            "/d/update",
            &[ct, ("if-match", &bad)],
            &body,
        )
        .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{bad}: {}", r.text());
    }
    for bad in [
        "{}".into(),
        json!(["CLEAR ALL", owner]).to_string(),
        review.envelope(" \t\n"),
        preview_body(PREVIEW_INSERT),
        format!("{body}{{}}"),
        r#"{"applyUpdate":"CLEAR ALL","datasetId":"bad"}"#.into(),
        format!(r#"{{"applyUpdate":"CLEAR ALL","datasetId":"{owner}","datasetId":"{owner}"}}"#),
        format!(r#"{{"applyUpdate":"CLEAR ALL","applyUpdate":"CLEAR ALL","datasetId":"{owner}"}}"#),
        json!({"applyUpdate":"CLEAR ALL", "datasetId":owner, "extra":false}).to_string(),
    ] {
        let r = call(&s.app, "POST", "/d/update", &[ct, cond], &bad).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{bad}: {}", r.text());
    }
    for query in [
        "update=CLEAR+ALL",
        "query=",
        "previewUpdate=",
        "applyUpdate=",
        "at=1",
        "changes=1",
        "dryRun=true",
        "dryRun=false",
        "entailments=false",
    ] {
        let r = call(
            &s.app,
            "POST",
            &format!("/d/update?{query}"),
            &[ct, cond],
            &body,
        )
        .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{query}: {}", r.text());
    }
    let root = call(&s.app, "POST", "/d?update=CLEAR+ALL", &[ct, cond], &body).await;
    assert_eq!(
        root.status,
        StatusCode::UNSUPPORTED_MEDIA_TYPE,
        "{}",
        root.text()
    );
    assert_eq!(s.head(), review.head);
    assert_eq!(s.ds().store.snapshot().len(), 2);
}

const FRESH_TURTLE: &str = "@prefix reviewed: <urn:reviewed:> .\nreviewed:new reviewed:property \"a fresh value in the reviewed write\" .\n";
const PREFIX_ONLY: &str = "@prefix reviewed: <urn:reviewed:> .\n";
const WITHOUT_PREFIX: &str = "<urn:new> <urn:p> <urn:value> .\n";

#[derive(Clone, Copy, Debug)]
enum Loader {
    Multipart,
    SingleLoad,
}

impl Loader {
    async fn send_turtle(
        self,
        s: &Server,
        review: Review,
        file: &std::path::Path,
        turtle: &str,
    ) -> Resp {
        match self {
            Loader::Multipart => review.turtle(&s.app, turtle).await,
            Loader::SingleLoad => {
                std::fs::write(file, turtle).unwrap();
                review
                    .apply(
                        &s.app,
                        "d@review",
                        &format!("LOAD <file://{}>", file.display()),
                    )
                    .await
            }
        }
    }
}

async fn protected_reviewed_load(loader: Loader) {
    let files = tempfile::tempdir().unwrap();
    let path = files.path().join("protected.ttl");
    let s = server_with_load_dir(
        StoreOptions {
            bulk_threshold: 1_000_000,
            ..Default::default()
        },
        Some(files.path()),
    );
    let ds = create_review(&s).await;
    let prior = Review::of(&ds);
    let seed = loader.send_turtle(&s, prior, &path, FRESH_TURTLE).await;
    prior.receipt(&seed, true);
    assert_eq!(seed.json()["commit"]["bulk"], false);
    let prefixes = ds.store.prefixes();
    assert_eq!(prefixes["reviewed"], "urn:reviewed:");
    s.ds().store.set_branch_protected("review", true).unwrap();
    ds.store
        .set_prefix_filter(Some(Arc::new(|name| name != "blocked")));
    let current = Review::of(&ds);
    let unchanged = || {
        assert_eq!(ds.store.snapshot().commit, current.head);
        assert_eq!(ds.store.snapshot().len(), 3);
        assert_eq!(ds.store.prefixes(), prefixes);
        assert_eq!(s.head(), prior.head);
    };

    stale(loader.send_turtle(&s, prior, &path, FRESH_TURTLE).await);
    unchanged();
    let full =
        r#"<urn:reviewed:new> <urn:reviewed:property> "a fresh value in the reviewed write" ."#;
    for turtle in [
        format!("@prefix another: <urn:another:> .\n{full}"),
        format!("@prefix blocked: <urn:blocked:> .\n{full}"),
        format!("@prefix reviewed: <urn:different:> .\n{full}"),
        format!("@prefix another: <urn:another:> .\n{FRESH_TURTLE}"),
        format!("{PREFIX_ONLY}{WITHOUT_PREFIX}"),
    ] {
        let r = loader.send_turtle(&s, current, &path, &turtle).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{turtle}: {}", r.text());
        assert_eq!(r.json()["code"], "branch-protected");
        assert!(r.json().get("commit").is_none());
        unchanged();
    }
    for turtle in [full, FRESH_TURTLE, PREFIX_ONLY] {
        let r = loader.send_turtle(&s, current, &path, turtle).await;
        current.receipt(&r, false);
        assert_eq!(r.json()["commit"]["parent"], prior.head);
        let count = match loader {
            Loader::Multipart => "count",
            Loader::SingleLoad => "inserted",
        };
        assert_eq!(r.json()[count], 0);
        unchanged();
    }
}

#[tokio::test]
async fn reviewed_protected_multipart_accepts_redundant_source_prefixes() {
    protected_reviewed_load(Loader::Multipart).await;
}

#[tokio::test]
async fn reviewed_protected_single_load_accepts_redundant_source_prefixes() {
    protected_reviewed_load(Loader::SingleLoad).await;
}

#[tokio::test]
async fn reviewed_protected_bulk_single_load_keeps_its_prefix_semantics() {
    let files = tempfile::tempdir().unwrap();
    let path = files.path().join("bulk.ttl");
    let s = server_with_load_dir(
        StoreOptions {
            bulk_threshold: 0,
            ..Default::default()
        },
        Some(files.path()),
    );
    let ds = create_review(&s).await;
    let review = Review::of(&ds);
    s.ds().store.set_branch_protected("review", true).unwrap();
    // An above-threshold repeat of a ground quad can still register a source
    // prefix under X16. A bulk multipart upload has different commit rules.
    let turtle = format!(
        "{PREFIX_ONLY}# {}\n<urn:a> <urn:p> \"1\" .\n",
        "padding".repeat(20)
    );
    let r = Loader::SingleLoad
        .send_turtle(&s, review, &path, &turtle)
        .await;
    review.receipt(&r, false);
    assert_eq!(r.json()["inserted"], 0);
    assert_eq!(ds.store.prefixes()["reviewed"], "urn:reviewed:");
    assert_eq!(ds.store.snapshot().commit, review.head);
}

#[derive(Clone, Copy, Debug)]
enum Change {
    Rename,
    Delete,
}

#[derive(Clone, Copy, Debug)]
enum Pause {
    Filtering,
    Published,
}

async fn reviewed_load_race(
    loader: Loader,
    change: Change,
    pause: Pause,
    turtle: &str,
    bulk: bool,
) {
    let files = tempfile::tempdir().unwrap();
    let path = files.path().join("review.ttl");
    std::fs::write(&path, turtle).unwrap();
    let s = server_with_load_dir(
        StoreOptions {
            bulk_threshold: if bulk { 0 } else { 1_000_000 },
            ..Default::default()
        },
        Some(files.path()),
    );
    let ds = create_review(&s).await;
    let review = Review::of(&ds);
    let (entered, waiting) = tokio::sync::oneshot::channel();
    let (release, resume) = std::sync::mpsc::channel();
    let gate = std::sync::Mutex::new(Some((entered, resume)));
    let stop = move || {
        if let Some((entered, resume)) = gate.lock().unwrap().take() {
            entered.send(()).unwrap();
            resume.recv_timeout(Duration::from_secs(30)).unwrap();
        }
    };
    match pause {
        Pause::Filtering => ds.store.set_prefix_filter(Some(Arc::new(move |name| {
            if name == "reviewed" {
                stop();
            }
            true
        }))),
        Pause::Published => ds
            .store
            .set_failpoint("commit-published", Some(Arc::new(move |_| stop()))),
    }
    let request = async {
        match loader {
            Loader::Multipart => review.turtle(&s.app, turtle).await,
            Loader::SingleLoad => {
                review
                    .apply(
                        &s.app,
                        "d@review",
                        &format!("LOAD <file://{}>", path.display()),
                    )
                    .await
            }
        }
    };
    tokio::pin!(request);
    tokio::select! {
        result = &mut request => panic!("{loader:?} returned before {pause:?}: {}", result.text()),
        ready = tokio::time::timeout(Duration::from_secs(10), waiting) => ready.unwrap().unwrap(),
    }
    // Observe the published snapshot without waiting for the paused writer.
    let visible = ds.store.snapshot().commit;
    let main = s.ds();
    let mutation = tokio::task::spawn_blocking(move || match change {
        Change::Rename => main.store.rename_branch("review", "moved").map(|_| ()),
        Change::Delete => main.store.delete_branch("review", true),
    });
    // Both operations may wait for the writer after publishing the table.
    // For rename also wait for the display name used by ordinary receipts.
    tokio::time::timeout(Duration::from_secs(10), async {
        while match change {
            Change::Rename => ds.store.branch_name() != "moved",
            Change::Delete => ds.store.branch_identity().is_some(),
        } {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("branch metadata did not change");
    release.send(()).unwrap();
    let r = request.await;
    mutation.await.unwrap().unwrap();
    match pause {
        Pause::Filtering => {
            assert_eq!(
                visible, review.head,
                "{loader:?} published before prefix filtering"
            );
            assert_eq!(ds.store.snapshot().commit, review.head);
            assert!(!ds.store.prefixes().contains_key("reviewed"));
            match change {
                Change::Rename => stale(r),
                Change::Delete => {
                    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
                    assert_eq!(r.json()["code"], "no-such-branch");
                    assert!(r.json().get("commit").is_none());
                }
            }
        }
        Pause::Published => {
            assert_eq!(visible, review.head + 1);
            review.receipt(&r, true);
            assert_eq!(r.json()["commit"]["bulk"], bulk);
            if matches!(change, Change::Rename) && turtle == FRESH_TURTLE {
                assert_eq!(
                    ds.store.prefixes().get("reviewed").map(String::as_str),
                    Some("urn:reviewed:")
                );
            }
        }
    }
    assert_eq!(s.head(), review.head);
}

#[tokio::test]
async fn reviewed_loads_check_the_name_after_prefix_filtering() {
    for loader in [Loader::Multipart, Loader::SingleLoad] {
        for change in [Change::Delete, Change::Rename] {
            reviewed_load_race(loader, change, Pause::Filtering, FRESH_TURTLE, false).await;
        }
        reviewed_load_race(loader, Change::Rename, Pause::Filtering, PREFIX_ONLY, false).await;
    }
}

#[tokio::test]
async fn reviewed_loads_keep_the_published_identity_after_rename() {
    for loader in [Loader::Multipart, Loader::SingleLoad] {
        for bulk in [false, true] {
            reviewed_load_race(loader, Change::Rename, Pause::Published, FRESH_TURTLE, bulk).await;
        }
    }
}

#[tokio::test]
async fn reviewed_loads_keep_the_published_receipt_after_deletion() {
    for loader in [Loader::Multipart, Loader::SingleLoad] {
        for turtle in [WITHOUT_PREFIX, FRESH_TURTLE] {
            reviewed_load_race(loader, Change::Delete, Pause::Published, turtle, false).await;
        }
        reviewed_load_race(loader, Change::Delete, Pause::Published, FRESH_TURTLE, true).await;
    }
}

#[tokio::test]
async fn reviewed_transactional_upload_keeps_the_inherited_head_on_no_change() {
    let s = server_with(StoreOptions {
        bulk_threshold: 1_000_000,
        ..Default::default()
    });
    let ds = create_review(&s).await;
    let review = Review::of(&ds);
    for turtle in ["<urn:a> <urn:p> \"1\" .\n", PREFIX_ONLY] {
        let r = review.turtle(&s.app, turtle).await;
        review.receipt(&r, false);
        assert_eq!(r.json()["count"], 0);
        assert_eq!(
            r.json()["commit"]["parent"],
            json!(s.ds().store.head_commit().parent())
        );
        assert_eq!(ds.store.snapshot().commit, review.head);
    }
    assert_eq!(
        ds.store.prefixes().get("reviewed").map(String::as_str),
        Some("urn:reviewed:")
    );
    assert!(!s.ds().store.prefixes().contains_key("reviewed"));
}

/// Every write that takes a precondition in its ordinary representation, as method, path
/// under the dataset, content type and body. Each changes the review branch, and a body
/// that can bind a prefix binds `reviewed`.
const ORDINARY: &[(&str, &str, &str, &str)] = &[
    ("POST", "/update", UPDATE, PREVIEW_INSERT),
    (
        "POST",
        "/update",
        "application/x-www-form-urlencoded",
        "update=INSERT%20DATA%20%7B%20%3Curn%3Aform%3E%20%3Curn%3Ap%3E%201%20%7D",
    ),
    (
        "POST",
        "/patch",
        "application/rdf-patch",
        "TX .\nPA \"reviewed\" <urn:reviewed:> .\nA <urn:patch> <urn:p> 1 .\nTC .\n",
    ),
    (
        "PATCH",
        "/patch",
        "application/rdf-patch",
        "D <urn:a> <urn:p> \"1\" .\n",
    ),
    (
        "POST",
        "",
        "application/rdf-patch",
        "A <urn:root> <urn:p> 1 .\n",
    ),
    (
        "PUT",
        "/data?graph=urn:g",
        TTL,
        "@prefix reviewed: <urn:reviewed:> . reviewed:put <urn:p> 1 .",
    ),
    ("POST", "/data?default", TTL, "<urn:post> <urn:p> 1 ."),
    (
        "POST",
        "/data?default&base=http://ex.org/&key=id",
        "text/csv",
        "id,name\n1,Ada\n",
    ),
    ("DELETE", "/data?graph=urn:g", TTL, ""),
];

async fn ordinary(app: &Router, i: usize, query: &str, header: (&str, &str)) -> Resp {
    ordinary_with(app, i, query, &[header]).await
}

async fn ordinary_with(app: &Router, i: usize, query: &str, headers: &[(&str, &str)]) -> Resp {
    let (method, path, media, body) = ORDINARY[i];
    let sep = if path.contains('?') { "&" } else { "?" };
    let query = if query.is_empty() {
        String::new()
    } else {
        format!("{sep}{query}")
    };
    call(
        app,
        method,
        &format!("/d@review{path}{query}"),
        &[&[("content-type", media)][..], headers].concat(),
        body,
    )
    .await
}

#[tokio::test]
async fn ordinary_representations_check_the_head_and_report_the_branch() {
    for (i, write) in ORDINARY.iter().enumerate() {
        let what = format!("{write:?}");
        let s = server();
        let ds = create_review(&s).await;
        let review = Review::of(&ds);
        let behind = Review {
            head: review.head + 1,
            ..review
        };
        let main = Review::of(&s.ds());
        for (name, value) in [
            ("if-match", behind.tag()),
            // the tag of another branch names another dataset
            ("if-match", main.tag()),
            ("if-none-match", review.tag()),
            ("if-none-match", "*".into()),
        ] {
            let r = ordinary(&s.app, i, "", (name, &value)).await;
            assert_eq!(
                r.status,
                StatusCode::PRECONDITION_FAILED,
                "{what} {name}: {}",
                r.text()
            );
            stale(r);
            let r = ordinary(&s.app, i, "dryRun=true", (name, &value)).await;
            assert_eq!(r.status, StatusCode::PRECONDITION_FAILED, "{what} {name}");
            assert_eq!(r.header("sparkles-dry-run").as_deref(), Some("true"));
            assert_eq!(r.json()["precondition"]["status"], "failed", "{what}");
            assert_eq!(ds.store.head_commit().seq, review.head, "{what}");
        }
        let preview = ordinary(&s.app, i, "dryRun=true", ("if-match", &review.tag())).await;
        assert_eq!(preview.status, StatusCode::OK, "{what}: {}", preview.text());
        assert_eq!(preview.json()["precondition"]["status"], "passed", "{what}");
        assert_eq!(preview.json()["head"], review.head, "{what}");
        assert_eq!(ds.store.head_commit().seq, review.head, "{what}");
        let r = ordinary(&s.app, i, "", ("if-match", &review.tag())).await;
        assert!(r.status.is_success(), "{what}: {} {}", r.status, r.text());
        assert_eq!(
            r.header("sparkles-commit"),
            Some((review.head + 1).to_string()),
            "{what}"
        );
        assert_eq!(
            r.header("sparkles-branch-id"),
            Some(review.branch.to_string()),
            "{what}"
        );
        assert_eq!(r.header("sparkles-branch").as_deref(), Some("review"));
        if write.0 == "DELETE" {
            // a graph that is gone answers 404 before any precondition
            let r = call(
                &s.app,
                "POST",
                "/d@review/update",
                &[("content-type", UPDATE)],
                "INSERT DATA { GRAPH <urn:g> { <urn:again> <urn:p> 1 } }",
            )
            .await;
            assert_eq!(r.status, StatusCode::OK, "{what}: {}", r.text());
        }
        stale(ordinary(&s.app, i, "", ("if-match", &review.tag())).await);
        assert_eq!(s.head(), main.head, "{what}");
    }
}

/// Which request [`reviewed_writes_recheck_after_waiting_for_the_writer`] races.
#[derive(Clone, Copy, Debug)]
enum Raced {
    Apply,
    Upload,
    Ordinary(usize, Condition),
    /// a stored update with `ifHead` alone
    Stored,
}

/// The one condition an ordinary write carries.
#[derive(Clone, Copy, Debug)]
enum Condition {
    IfMatch,
    /// a tag that never names the branch's head, so only the branch's name can refuse
    IfNoneMatch,
    Expect,
}

/// Hold the writer until the HTTP request has selected its store and reached
/// the writer. A rename publishes its table change before reading branch heads.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reviewed_writes_recheck_after_waiting_for_the_writer() {
    async fn until(ready: impl Fn() -> bool) {
        tokio::time::timeout(Duration::from_secs(10), async {
            while !ready() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("request did not reach the race barrier");
    }
    let mut cases = vec![
        (Raced::Apply, false),
        (Raced::Apply, true),
        (Raced::Upload, true),
    ];
    for (i, write) in ORDINARY.iter().enumerate() {
        cases.push((Raced::Ordinary(i, Condition::IfMatch), true));
        cases.push((Raced::Ordinary(i, Condition::IfNoneMatch), true));
        if write.2 == "application/rdf-patch" {
            cases.push((Raced::Ordinary(i, Condition::Expect), true));
        }
    }
    cases.push((Raced::Stored, true));
    for (raced, rename) in cases {
        let s = server_with(StoreOptions {
            group_commit: true,
            ..Default::default()
        });
        let ds = create_review(&s).await;
        // a run resolves its name in the branch's own catalog, which starts empty
        let mark = r#"{"kind":"update","query":"INSERT DATA { <urn:stored> <urn:p> 1 }"}"#;
        ds.dataset
            .queries()
            .put(
                "mark",
                serde_json::from_str(mark).unwrap(),
                Default::default(),
            )
            .unwrap();
        let review = Review::of(&ds);
        let holder = ds.clone();
        let (locked, acquired) = tokio::sync::oneshot::channel();
        let (release, released) = std::sync::mpsc::channel();
        let writer = tokio::task::spawn_blocking(move || {
            let mut txn = holder.store.write();
            locked.send(()).unwrap();
            released.recv_timeout(Duration::from_secs(30)).unwrap();
            if !rename {
                let iri = |s: &str| oxrdf::NamedNode::new(s).unwrap();
                let q = oxrdf::Quad::new(
                    iri("urn:intervening"),
                    iri("urn:p"),
                    iri("urn:value"),
                    oxrdf::GraphName::DefaultGraph,
                );
                let ids = txn.encode_quad(&q, &mut Default::default()).unwrap();
                txn.insert(ids).unwrap();
                txn.commit().unwrap();
            }
        });
        acquired.await.unwrap();
        let app = s.app.clone();
        let request =
            async move {
                match raced {
                    Raced::Upload => review.upload(&app, "d@review").await,
                    Raced::Apply => review.apply(&app, "d@review", PREVIEW_INSERT).await,
                    Raced::Ordinary(i, Condition::IfMatch) => {
                        ordinary(&app, i, "", ("if-match", review.tag().as_str())).await
                    }
                    Raced::Ordinary(i, Condition::IfNoneMatch) => {
                        let other = Review {
                            head: review.head + 100,
                            ..review
                        };
                        ordinary(&app, i, "", ("if-none-match", other.tag().as_str())).await
                    }
                    Raced::Ordinary(i, Condition::Expect) => {
                        let expect =
                            format!("expect=urn:uuid:{}%23commit:{}", review.branch, review.head);
                        ordinary_with(&app, i, &expect, &[]).await
                    }
                    Raced::Stored => call(
                        &app,
                        "POST",
                        &format!(
                            "/api/v1/datasets/d/stored-queries/mark/run?branch=review&ifHead={}",
                            review.head
                        ),
                        &[("content-type", "application/x-www-form-urlencoded")],
                        "",
                    )
                    .await,
                }
            };
        // Poll both on this task. Only the blocking retry can still be
        // waiting once an in-place attempt has returned Pending.
        tokio::pin!(request);
        tokio::select! {
            biased;
            r = &mut request => {
                panic!("{raced:?} returned before writer release: {}", r.text())
            }
            () = until(|| ds.store.writers_waiting() > 0) => {}
        }
        let renamed = if rename {
            let main = s.ds();
            let task = tokio::task::spawn_blocking(move || {
                main.store.rename_branch("review", "moved").unwrap()
            });
            until(|| {
                ds.store
                    .branch_identity()
                    .is_some_and(|(name, _)| name == "moved")
            })
            .await;
            Some(task)
        } else {
            None
        };
        release.send(()).unwrap();
        writer.await.unwrap();
        if let Some(task) = renamed {
            task.await.unwrap();
        }
        let refused = request.await;
        assert_eq!(
            refused.status,
            StatusCode::PRECONDITION_FAILED,
            "{raced:?}: {}",
            refused.text()
        );
        stale(refused);
        assert!(
            !ds.store.prefixes().contains_key("reviewed"),
            "{raced:?} left a prefix of a refused write"
        );
        let name = if rename { "moved" } else { "review" };
        assert_eq!(ds.store.head_commit().seq, review.head + u64::from(!rename));
        assert_eq!(ds.store.snapshot().len(), 2 + u64::from(!rename));
        assert!(!preview_insert_visible(&s.app, name).await);
        assert_eq!(s.head(), review.head);
    }
}

/// Writes that change no data on a protected branch: a prefix the dataset lacks is refused
/// by the preview and by the write, and one it has is accepted by both.
#[tokio::test]
async fn protected_prefix_changes_are_previewed_as_they_are_published() {
    const SAME: &str = "<urn:b> <urn:p> \"2\" .\n";
    let s = server();
    let ds = create_review(&s).await;
    ds.store.set_prefix("reviewed", "urn:reviewed:").unwrap();
    s.ds().store.set_branch_protected("review", true).unwrap();
    let review = Review::of(&ds);
    let prefixes = ds.store.prefixes();
    let tag = review.tag();
    let behind = Review {
        head: review.head + 1,
        ..review
    }
    .tag();
    let turtle = |prefix: &str| format!("@prefix {prefix} .\n{SAME}");
    let patch = "application/rdf-patch";
    for (method, path, media, body, refused) in [
        (
            "PUT",
            "/data?graph=urn:g",
            TTL,
            turtle("reviewed: <urn:reviewed:>"),
            false,
        ),
        (
            "PUT",
            "/data?graph=urn:g",
            TTL,
            turtle("fresh: <urn:fresh:>"),
            true,
        ),
        (
            "PUT",
            "/data?graph=urn:g",
            TTL,
            turtle("reviewed: <urn:other:>"),
            true,
        ),
        (
            "POST",
            "/data?graph=urn:g",
            TTL,
            turtle("reviewed: <urn:reviewed:>"),
            false,
        ),
        (
            "POST",
            "/data?graph=urn:g",
            TTL,
            turtle("fresh: <urn:fresh:>"),
            true,
        ),
        (
            "POST",
            "/patch?",
            patch,
            "PA \"reviewed\" <urn:reviewed:> .\n".into(),
            false,
        ),
        ("POST", "/patch?", patch, "PD \"absent\" .\n".into(), false),
        (
            "POST",
            "/patch?",
            patch,
            "PA \"fresh\" <urn:fresh:> .\n".into(),
            true,
        ),
        ("POST", "/patch?", patch, "PD \"reviewed\" .\n".into(), true),
    ] {
        for dry in ["true", "false"] {
            let what = format!("{method} {path} {body} dryRun={dry}");
            let uri = format!("/d@review{path}&dryRun={dry}&receipt=true");
            let send = async |tag: &str| {
                let headers = [("content-type", media), ("if-match", tag)];
                call(&s.app, method, &uri, &headers, &body).await
            };
            // a stale tag is reported before the protection
            let r = send(&behind).await;
            assert_eq!(
                r.status,
                StatusCode::PRECONDITION_FAILED,
                "{what}: {}",
                r.text()
            );
            let r = send(&tag).await;
            if refused {
                assert_eq!(r.status, StatusCode::FORBIDDEN, "{what}: {}", r.text());
                assert_eq!(r.json()["code"], "branch-protected", "{what}");
            } else {
                assert!(r.status.is_success(), "{what}: {} {}", r.status, r.text());
                assert_eq!(r.json()["committed"], false, "{what}");
            }
            if dry == "true" && !refused {
                assert_eq!(r.json()["outcome"], "no-change", "{what}");
            }
            assert_eq!(ds.store.prefixes(), prefixes, "{what}");
            assert_eq!(ds.store.head_commit().seq, review.head, "{what}");
        }
    }
    // a patch needs no condition to be held to the protection
    for dry in ["true", "false"] {
        let r = call(
            &s.app,
            "POST",
            &format!("/d@review/patch?dryRun={dry}"),
            &[("content-type", patch)],
            "PA \"fresh\" <urn:fresh:> .\n",
        )
        .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
        assert_eq!(ds.store.prefixes(), prefixes);
    }
}

/// Stop each ordinary write just after its commit is published, change the branch, and
/// let the handler answer. The commit is earned, so the answer is its receipt, and the
/// body and the headers name the branch the write was published on.
#[tokio::test]
async fn conditional_writes_keep_the_published_branch_and_prefixes() {
    for change in [Change::Rename, Change::Delete] {
        for (i, write) in ORDINARY.iter().enumerate() {
            let what = format!("{change:?} {write:?}");
            let s = server();
            let ds = create_review(&s).await;
            let review = Review::of(&ds);
            let (entered, waiting) = tokio::sync::oneshot::channel();
            let (release, resume) = std::sync::mpsc::channel::<()>();
            let gate = std::sync::Mutex::new(Some((entered, resume)));
            ds.store.set_failpoint(
                "commit-published",
                Some(Arc::new(move |_| {
                    if let Some((entered, resume)) = gate.lock().unwrap().take() {
                        entered.send(()).unwrap();
                        resume.recv_timeout(Duration::from_secs(30)).unwrap();
                    }
                })),
            );
            let tag = review.tag();
            let request = ordinary(&s.app, i, "receipt=true", ("if-match", &tag));
            tokio::pin!(request);
            tokio::select! {
                r = &mut request => panic!("{what} returned too early: {}", r.text()),
                ready = tokio::time::timeout(Duration::from_secs(10), waiting) => {
                    ready.unwrap().unwrap()
                }
            }
            let main = s.ds();
            let mutation = tokio::task::spawn_blocking(move || match change {
                Change::Rename => main.store.rename_branch("review", "moved").map(|_| ()),
                Change::Delete => main.store.delete_branch("review", true),
            });
            tokio::time::timeout(Duration::from_secs(10), async {
                while match change {
                    Change::Rename => ds.store.branch_name() != "moved",
                    Change::Delete => ds.store.branch_identity().is_some(),
                } {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("branch metadata did not change");
            release.send(()).unwrap();
            let r = request.await;
            mutation.await.unwrap().unwrap();
            assert!(r.status.is_success(), "{what}: {} {}", r.status, r.text());
            let doc = r.json();
            assert_eq!(doc["branch"], "review", "{what}");
            assert_eq!(doc["committed"], true, "{what}");
            assert_eq!(doc["commit"]["seq"], review.head + 1, "{what}");
            assert_eq!(r.header("sparkles-branch").as_deref(), Some("review"));
            assert_eq!(
                r.header("sparkles-branch-id"),
                Some(review.branch.to_string()),
                "{what}"
            );
            assert_eq!(
                r.header("sparkles-commit"),
                Some((review.head + 1).to_string()),
                "{what}"
            );
            if matches!(change, Change::Rename) && write.3.contains("reviewed") {
                assert_eq!(ds.store.prefixes()["reviewed"], "urn:reviewed:", "{what}");
            }
        }
    }
}

#[tokio::test]
async fn reviewed_main_writes_share_the_grouped_writer_and_respect_protection() {
    let s = server_with(StoreOptions {
        group_commit: true,
        ..Default::default()
    });
    let review = Review::of(&s.ds());
    let a = review.apply(&s.app, "d", PREVIEW_INSERT);
    let b = review.apply(&s.app, "d", "INSERT DATA { <urn:other> <urn:p> 1 }");
    let (a, b) = tokio::join!(a, b);
    let (ok, refused) = if a.status == StatusCode::OK {
        (a, b)
    } else {
        (b, a)
    };
    assert_eq!(ok.status, StatusCode::OK, "{}", ok.text());
    assert_eq!(ok.json()["committed"], true);
    assert_eq!(ok.json()["commit"]["parent"], review.head);
    assert!(ok.header("sparkles-branch-id").is_none());
    stale(refused);
    assert_eq!(s.head(), review.head + 1);
    s.ds().store.set_branch_protected("main", true).unwrap();
    let r = Review::of(&s.ds())
        .apply(&s.app, "d", "INSERT DATA { <urn:protected> <urn:p> 1 }")
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    assert_eq!(r.json()["code"], "branch-protected");
    assert_eq!(s.head(), review.head + 1);
}

#[tokio::test]
async fn preview_representation_uses_the_branch_without_publishing() {
    let s = server();
    let r = call(
        &s.app,
        "POST",
        "/api/v1/datasets/d/branches",
        &[("content-type", "application/json")],
        r#"{"name":"review"}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let main_head = s.head();
    let branch = s.state.branch_dataset(&s.ds(), "review").unwrap();
    let head = branch.store.head_commit().seq;
    let before = s.files();
    let r = call(
        &s.app,
        "POST",
        "/d/update?branch=review&changes=20",
        &[
            (
                "content-type",
                "Application/Vnd.Sparkles.Update-Preview+Json; charset=utf-8",
            ),
            ("accept", "application/json"),
            ("sparkles-commit-message", "try the change"),
        ],
        &preview_body(PREVIEW_INSERT),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.header("sparkles-dry-run").as_deref(), Some("true"));
    assert_eq!(
        r.header("sparkles-dry-run-outcome").as_deref(),
        Some("commit")
    );
    assert_eq!(r.header("sparkles-branch").as_deref(), Some("review"));
    assert_eq!(r.header("sparkles-commit"), Some(head.to_string()));
    let report = r.json();
    assert_eq!(report["dryRun"], true);
    assert_eq!(report["wouldCommit"], true);
    assert_eq!(report["committed"], false);
    assert_eq!(report["head"], head);
    assert_eq!(report["commit"]["inserted"], 1);
    assert_eq!(report["changes"]["quads"][0]["subject"], "<urn:preview>");
    assert!(
        report["changes"]["quads"][0]["object"]
            .as_str()
            .unwrap()
            .contains("&update=INSERT&query=ASK")
    );
    assert_eq!(branch.store.head_commit().seq, head);
    assert_eq!(s.head(), main_head);
    assert_eq!(s.files(), before);
    assert!(!preview_insert_visible(&s.app, "review").await);
    assert!(!preview_insert_visible(&s.app, "main").await);
    let changes = call(
        &s.app,
        "GET",
        &format!("/api/v1/datasets/d/change-feed?branch=review&after={head}"),
        &[],
        "",
    )
    .await;
    assert_eq!(changes.status, StatusCode::OK, "{}", changes.text());
    assert_eq!(changes.json()["commits"], json!([]));

    let write = call(
        &s.app,
        "POST",
        "/d/update?branch=review&receipt=true",
        &[
            ("content-type", UPDATE),
            ("sparkles-commit-message", "try the change"),
        ],
        PREVIEW_INSERT,
    )
    .await;
    assert_eq!(write.status, StatusCode::OK, "{}", write.text());
    assert!(write.header("sparkles-dry-run").is_none());
    assert_eq!(write.json()["committed"], true);
    assert_eq!(
        bare(write.json()["commit"].clone()),
        bare(report["commit"].clone())
    );
    assert_eq!(branch.store.head_commit().seq, head + 1);
    assert!(preview_insert_visible(&s.app, "review").await);
    assert!(!preview_insert_visible(&s.app, "main").await);

    let form = format!("update={}", urlencode(PREVIEW_INSERT));
    let write = call(
        &s.app,
        "POST",
        "/d/update",
        &[("content-type", "application/x-www-form-urlencoded")],
        &form,
    )
    .await;
    assert_eq!(write.status, StatusCode::OK, "{}", write.text());
    assert!(write.header("sparkles-dry-run").is_none());
    assert_eq!(s.head(), main_head + 1);
    assert!(preview_insert_visible(&s.app, "main").await);
}

#[tokio::test]
async fn preview_representation_rejects_ambiguous_or_malformed_requests() {
    let s = server();
    let head = s.head();
    let body = preview_body(PREVIEW_INSERT);
    let insert = urlencode(PREVIEW_INSERT);
    let uri_update = format!("/d/update?%75pdate={insert}");
    type PreviewCase<'a> = (&'a str, &'a [(&'a str, &'a str)], &'a str);
    let cases: &[PreviewCase<'_>] = &[
        ("/d/update", &[], ""),
        ("/d/update", &[], "{}"),
        ("/d/update", &[], r#"{"previewUpdate":null}"#),
        ("/d/update", &[], r#"{"previewUpdate":" \t\n"}"#),
        (
            "/d/update",
            &[],
            r#"["INSERT DATA { <urn:preview> <urn:p> 1 }"]"#,
        ),
        (
            "/d/update",
            &[],
            r#"{"previewUpdate":"INSERT DATA {}","previewUpdate":"CLEAR ALL"}"#,
        ),
        (
            "/d/update",
            &[],
            r#"{"previewUpdate":"CLEAR ALL","update":"CLEAR ALL"}"#,
        ),
        (
            "/d/update",
            &[],
            r#"{"previewUpdate":"CLEAR ALL","dryRun":false}"#,
        ),
        (
            "/d/update",
            &[],
            r#"{"previewUpdate":"CLEAR ALL","other":true}"#,
        ),
        ("/d/update", &[], r#"{"previewUpdate":"CLEAR ALL"}{}"#),
        ("/d/update", &[], r#"{"previewUpdate":"not an update"}"#),
        (&uri_update, &[], &body),
        ("/d/update?query=", &[], &body),
        ("/d/update?previewUpdate=", &[], &body),
        ("/d/update?dryRun=false", &[], &body),
        ("/d/update?dryRun=true&dryRun=0", &[], &body),
        ("/d/update?dryRun=ture", &[], &body),
        (
            "/d/update?dryRun=true",
            &[("sparkles-dry-run", "false")],
            &body,
        ),
        (
            "/d/update",
            &[("sparkles-dry-run", "true"), ("sparkles-dry-run", "off")],
            &body,
        ),
        (
            "/d/update",
            &[("sparkles-dry-run", "true"), ("sparkles-dry-run", "0")],
            &body,
        ),
        ("/d/update?changes=10001", &[], &body),
    ];
    for &(uri, extra, payload) in cases {
        let mut headers = vec![("content-type", UPDATE_PREVIEW)];
        headers.extend_from_slice(extra);
        let r = call(&s.app, "POST", uri, &headers, payload).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{uri}: {}", r.text());
        assert!(r.header("sparkles-dry-run").is_none());
        assert_eq!(s.head(), head);
    }
    for uri in ["/d", &format!("/d?update={insert}")] {
        let r = call(
            &s.app,
            "POST",
            uri,
            &[("content-type", UPDATE_PREVIEW)],
            &body,
        )
        .await;
        assert_eq!(
            r.status,
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "{uri}: {}",
            r.text()
        );
    }
    let r = call(
        &s.app,
        "POST",
        "/d/update?dryRun=1",
        &[
            ("content-type", UPDATE_PREVIEW),
            ("sparkles-dry-run", "true"),
        ],
        &body,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["dryRun"], true);
    assert_eq!(s.head(), head);
    assert!(!preview_insert_visible(&s.app, "main").await);
}

// The dispatch match and missing-update check are pinned to
// c4fd43548:crates/sparkles-http/src/sparql.rs, including the URI fallback.
// Only the recognized legacy update reaches the shared executor in this fixture.
async fn legacy_update_at_c4fd43548(
    State(st): St,
    Path(name): Path<String>,
    uri: Uri,
    headers: HeaderMap,
    UpdateBody(body): UpdateBody,
) -> ApiResult {
    let ds = dataset(&st, &name)?;
    let mut params = Params::from_query(&uri);
    let ct = content_type(&headers);
    let update = match ct.as_str() {
        "application/sparql-update" => String::from_utf8_lossy(&body).into_owned(),
        "application/x-www-form-urlencoded" => {
            params.extend_form(&body);
            params.get("update").unwrap_or_default().to_string()
        }
        _ => params.get("update").unwrap_or_default().to_string(),
    };
    history::reject_at(&params)?;
    if update.trim().is_empty() {
        return Err(err(StatusCode::BAD_REQUEST, "missing 'update' parameter"));
    }
    execute_update(
        st,
        ds,
        Principal::local(),
        params,
        headers,
        update,
        true,
        |_| Ok(()),
    )
    .await
}

#[tokio::test]
async fn preview_representation_is_inert_on_legacy_dispatch() {
    let s = server();
    let old = Router::new()
        .route("/{ds}/update", post(legacy_update_at_c4fd43548))
        .with_state(s.state.clone());
    let head = s.head();
    let before = s.files();
    let body = preview_body(PREVIEW_INSERT);
    for ct in [
        Some(UPDATE_PREVIEW),
        None,
        Some("application/x-www-form-urlencoded"),
        Some(UPDATE),
    ] {
        let headers: Vec<_> = ct.map(|ct| ("content-type", ct)).into_iter().collect();
        let r = call(&old, "POST", "/d/update?changes=20", &headers, &body).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{ct:?}: {}", r.text());
        assert!(r.header("sparkles-dry-run").is_none());
        if ct != Some(UPDATE) {
            assert_eq!(r.json()["error"], "missing 'update' parameter");
        }
        assert_eq!(s.head(), head);
        assert_eq!(s.files(), before);
        assert!(!preview_insert_visible(&s.app, "main").await);
    }

    let review = Review::of(&s.ds());
    let apply = review.envelope(PREVIEW_INSERT);
    assert!(!apply.contains('&'));
    for ct in [
        Some(APPLY),
        None,
        Some("application/x-www-form-urlencoded"),
        Some(UPDATE),
    ] {
        let tag = review.tag();
        let mut headers = vec![("if-match", tag.as_str())];
        if let Some(ct) = ct {
            headers.push(("content-type", ct));
        }
        let r = call(&old, "POST", "/d/update?receipt=true", &headers, &apply).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{ct:?}: {}", r.text());
        if ct != Some(UPDATE) {
            assert_eq!(r.json()["error"], "missing 'update' parameter");
        }
        assert_eq!(s.head(), head);
        assert_eq!(s.files(), before);
    }
    // A server with preview support must not interpret Apply as a preview.
    let r = call(
        &s.app,
        "POST",
        "/d/update",
        &[("content-type", UPDATE_PREVIEW)],
        &apply,
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(r.header("accept-post").is_none());
    assert_eq!(s.head(), head);

    // The old endpoint can commit the same update when sent as a deliberate write.
    let r = call(
        &old,
        "POST",
        "/d/update",
        &[("content-type", UPDATE)],
        PREVIEW_INSERT,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(s.head(), head + 1);
    assert!(preview_insert_visible(&s.app, "main").await);
}

#[tokio::test]
async fn graph_store_writes_and_uploads() {
    for bulk in [false, true] {
        let s = server_with(StoreOptions {
            bulk_threshold: if bulk { 5 } else { 1_000_000 },
            ..Default::default()
        });
        let body: String = (0..12)
            .map(|i| format!("<urn:x{i}> <urn:p> \"v{i}\" .\n"))
            .collect();
        let half: String = (6..18)
            .map(|i| format!("<urn:x{i}> <urn:p> \"v{i}\" .\n"))
            .collect();
        let (p, _) = preview_then_write(
            &s,
            "PUT",
            "/d/data?graph=urn:g",
            &[("content-type", TTL)],
            &body,
        )
        .await;
        assert_eq!(p["commit"]["kind"], "gsp-put");
        assert_eq!(p["commit"]["bulk"], json!(bulk));
        let (p, _) = preview_then_write(
            &s,
            "PUT",
            "/d/data?graph=urn:g",
            &[("content-type", TTL)],
            &half,
        )
        .await;
        // only the difference is listed
        assert_eq!(p["changes"]["total"], 12, "{p}");
        let (p, _) = preview_then_write(
            &s,
            "POST",
            "/d/data?default",
            &[("content-type", TTL)],
            &body,
        )
        .await;
        assert_eq!(p["commit"]["kind"], "gsp-post");
        let quads = "<urn:q> <urn:p> \"q\" <urn:g2> .\n<urn:q> <urn:p> \"r\" .\n";
        let (p, _) =
            preview_then_write(&s, "POST", "/d/upload", &[("content-type", NQ)], quads).await;
        assert_eq!(p["commit"]["kind"], "upload");
        let (p, _) = preview_then_write(&s, "DELETE", "/d/data?graph=urn:g", &[], "").await;
        assert_eq!(p["commit"]["kind"], "gsp-delete");
        assert_eq!(
            p["graphs"],
            json!([{ "graph": "urn:g", "inserted": 0, "deleted": 12 }])
        );
        let (p, _) = preview_then_write(&s, "PUT", "/d/data", &[("content-type", NQ)], quads).await;
        assert_eq!(p["commit"]["kind"], "gsp-put");
        // a missing graph is missing in a dry run too
        let r = call(&s.app, "DELETE", "/d/data?graph=urn:none&dryRun", &[], "").await;
        assert_eq!(r.status, StatusCode::NOT_FOUND);
    }
}

#[tokio::test]
async fn rdf_patches() {
    let s = server();
    let head = s.head();
    let id = s.ds().store.dataset_id();
    let r = call(
        &s.app,
        "POST",
        "/d/update?dryRun=true",
        &[
            ("content-type", UPDATE),
            ("accept", "application/rdf-patch"),
        ],
        "DELETE DATA { <urn:a> <urn:p> \"1\" } ; INSERT DATA { <urn:c> <urn:p> \"3\" }",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(
        r.header("content-type")
            .unwrap()
            .starts_with("application/rdf-patch")
    );
    assert_eq!(
        r.header("sparkles-dry-run-outcome").as_deref(),
        Some("commit")
    );
    let want = format!(
        "H id <urn:uuid:{id}#commit:{}> .\nH prev <urn:uuid:{id}#commit:{head}> .\nTX .\nD <urn:a> <urn:p> \"1\" .\nA <urn:c> <urn:p> \"3\" .\nTC .\n",
        head + 1
    );
    assert_eq!(r.text(), want);
    // the binary form
    let r = call(
        &s.app,
        "PUT",
        "/d/data?graph=urn:g&dryRun",
        &[
            ("content-type", TTL),
            ("accept", "application/rdf-patch+thrift"),
        ],
        "<urn:n> <urn:p> 1 .",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(
        r.header("content-type").as_deref(),
        Some("application/rdf-patch+thrift")
    );
    assert!(!r.body.is_empty());
    assert_eq!(s.head(), head);
}

#[tokio::test]
async fn preconditions_are_reported_with_the_rest() {
    let s = server();
    let tag = call(&s.app, "GET", "/d/data?graph=urn:g", &[], "")
        .await
        .header("etag")
        .unwrap();
    let r = call(
        &s.app,
        "PUT",
        "/d/data?graph=urn:g&dryRun=true",
        &[("content-type", TTL), ("if-match", &tag)],
        "<urn:n> <urn:p> 1 .",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["precondition"], json!({ "status": "passed" }));
    call(
        &s.app,
        "POST",
        "/d/update",
        &[("content-type", UPDATE)],
        "INSERT DATA { <urn:later> <urn:p> 1 }",
    )
    .await;
    let head = s.head();
    let r = call(
        &s.app,
        "PUT",
        "/d/data?graph=urn:g&dryRun=true",
        &[("content-type", TTL), ("if-match", &tag)],
        "<urn:n> <urn:p> 1 .",
    )
    .await;
    assert_eq!(r.status, StatusCode::PRECONDITION_FAILED, "{}", r.text());
    assert_eq!(r.header("sparkles-dry-run").as_deref(), Some("true"));
    assert_eq!(
        r.header("sparkles-dry-run-outcome").as_deref(),
        Some("precondition-failed")
    );
    let j = r.json();
    assert_eq!(
        (&j["outcome"], &j["code"], &j["precondition"]["status"]),
        (
            &json!("precondition-failed"),
            &json!("precondition-failed"),
            &json!("failed")
        )
    );
    // the rest of the preview is there
    assert_eq!(j["commit"]["inserted"], 1);
    assert_eq!(j["graphs"][0]["graph"], "urn:g");
    let ordinary = call(
        &s.app,
        "PUT",
        "/d/data?graph=urn:g",
        &[("content-type", TTL), ("if-match", &tag)],
        "<urn:n> <urn:p> 1 .",
    )
    .await;
    assert_eq!(ordinary.status, StatusCode::PRECONDITION_FAILED);
    assert!(ordinary.header("sparkles-dry-run").is_none());
    assert!(ordinary.header("sparkles-dry-run-outcome").is_none());
    assert_eq!(ordinary.json()["code"], "precondition-failed");
    assert_eq!(s.head(), head);
}

#[tokio::test]
async fn the_quota_is_reported() {
    let s = server();
    let store = &s.ds().store;
    let head = s.head();
    let update = format!("INSERT DATA {{ <urn:big:{}> <urn:p> 1 }}", "x".repeat(1024));
    let headers = [
        ("content-type", UPDATE),
        ("sparkles-commit-message", "check projected storage"),
    ];
    // Finish the seed load and count quota.json itself before setting the ten-byte margin.
    store.flush_change_log().unwrap();
    store.set_quota(Some(store.disk_usage())).unwrap();
    store.invalidate_quota();
    let used = store.disk_usage();
    store.set_quota(Some(used + 10)).unwrap();
    store.invalidate_quota();
    assert_eq!(store.disk_usage(), used);
    let before = s.files();
    let r = call(&s.app, "POST", "/d/update?dryRun=true", &headers, &update).await;
    assert_eq!(r.status, StatusCode::INSUFFICIENT_STORAGE, "{}", r.text());
    let j = r.json();
    assert_eq!(j["outcome"], "storage-refused");
    assert_eq!(j["budget"], "dataset-bytes");
    assert_eq!(j["storage"]["status"], "refused");
    assert_eq!(j["storage"]["budget"], "dataset-bytes");
    assert_eq!(j["storage"]["used"], used);
    assert_eq!(j["limit"], used + 10);
    assert_eq!(j["storage"]["limit"], used + 10);
    assert!(j["storage"]["projected"].as_u64().unwrap() > used + 10);
    assert_eq!(j["requested"], j["storage"]["projected"]);
    assert_eq!(s.head(), head);
    assert_eq!(s.files(), before);
    let r = call(
        &s.app,
        "POST",
        "/d/update",
        &[
            ("content-type", UPDATE_PREVIEW),
            ("accept", "application/json"),
            ("sparkles-commit-message", "check projected storage"),
        ],
        &preview_body(&update),
    )
    .await;
    assert_eq!(r.status, StatusCode::INSUFFICIENT_STORAGE, "{}", r.text());
    assert_eq!(r.header("sparkles-dry-run").as_deref(), Some("true"));
    assert_eq!(
        r.header("sparkles-dry-run-outcome").as_deref(),
        Some("storage-refused")
    );
    assert_eq!(r.json(), j);
    assert_eq!(s.head(), head);
    assert_eq!(s.files(), before);
    // the real write gets the same refusal
    let real = call(&s.app, "POST", "/d/update", &headers, &update).await;
    assert_eq!(real.status, StatusCode::INSUFFICIENT_STORAGE);
    assert!(real.header("sparkles-dry-run").is_none());
    assert!(real.header("sparkles-dry-run-outcome").is_none());
    let refusal = real.json();
    for key in ["error", "budget", "limit", "requested"] {
        assert_eq!(refusal[key], j[key], "{key}");
    }
    assert_eq!(s.head(), head);
    // deletes fit
    let r = call(
        &s.app,
        "POST",
        "/d/update?dryRun=true",
        &[("content-type", UPDATE)],
        "DELETE DATA { <urn:a> <urn:p> \"1\" }",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
}

#[tokio::test]
async fn preview_representation_reports_storage_full_without_a_budget() {
    let dir = tempfile::tempdir().unwrap();
    let opts = StoreOptions {
        max_memory_bytes: Some(64 << 10),
        ..Default::default()
    };
    let st = Arc::new(AppState::new(dir.path(), opts, Duration::from_secs(30)).unwrap());
    st.attach("mem", DbType::Mem, None).unwrap();
    let ds = st.get("mem").unwrap();
    let head = ds.store.head_commit().seq;
    let app = router(st);
    let update = format!(
        "INSERT DATA {{ <urn:s> <urn:p> \"{}\" }}",
        "x".repeat(128 << 10)
    );
    let envelope = preview_body(&update);
    for (uri, ct, body) in [
        ("/mem/update?dryRun=true", UPDATE, update.as_str()),
        ("/mem/update", UPDATE_PREVIEW, envelope.as_str()),
    ] {
        let r = call(
            &app,
            "POST",
            uri,
            &[("content-type", ct), ("accept", "application/rdf-patch")],
            body,
        )
        .await;
        assert_eq!(
            r.status,
            StatusCode::INSUFFICIENT_STORAGE,
            "{uri}: {}",
            r.text()
        );
        assert_eq!(
            r.header("content-type").as_deref(),
            Some("application/json")
        );
        assert_eq!(r.header("sparkles-dry-run").as_deref(), Some("true"));
        assert_eq!(
            r.header("sparkles-dry-run-outcome").as_deref(),
            Some("storage-refused")
        );
        let j = r.json();
        assert!(j["commit"].is_object(), "{j}");
        assert_eq!(j["outcome"], "storage-refused");
        assert_eq!(j["code"], "storage-full");
        assert_eq!(j["storage"]["code"], "storage-full");
        assert!(j["error"].is_string(), "{j}");
        assert!(j.get("budget").is_none(), "{j}");
    }
    let ordinary = call(
        &app,
        "POST",
        "/mem/update",
        &[("content-type", UPDATE)],
        &update,
    )
    .await;
    assert_eq!(
        ordinary.status,
        StatusCode::INSUFFICIENT_STORAGE,
        "{}",
        ordinary.text()
    );
    assert!(ordinary.header("sparkles-dry-run").is_none());
    assert!(ordinary.header("sparkles-dry-run-outcome").is_none());
    assert_eq!(ordinary.json()["code"], "storage-full");
    assert!(ordinary.json().get("budget").is_none());
    assert_eq!(ds.store.head_commit().seq, head);
    assert!(ds.store.snapshot().is_empty());
}

#[tokio::test]
async fn preview_representation_keeps_patch_size_failure_unmarked() {
    let dir = tempfile::tempdir().unwrap();
    let mut st =
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
    st.limits.max_export_bytes = Some(1);
    let st = Arc::new(st);
    st.attach("mem", DbType::Mem, None).unwrap();
    let ds = st.get("mem").unwrap();
    let head = ds.store.head_commit().seq;
    let app = router(st);
    let update = "INSERT DATA { <urn:s> <urn:p> 1 }";
    let envelope = preview_body(update);
    for (uri, ct, body) in [
        ("/mem/update?dryRun=true", UPDATE, update),
        ("/mem/update", UPDATE_PREVIEW, envelope.as_str()),
    ] {
        let r = call(
            &app,
            "POST",
            uri,
            &[("content-type", ct), ("accept", "application/rdf-patch")],
            body,
        )
        .await;
        assert_eq!(r.status, StatusCode::INSUFFICIENT_STORAGE, "{}", r.text());
        assert!(r.header("sparkles-dry-run").is_none());
        assert!(r.header("sparkles-dry-run-outcome").is_none());
        let j = r.json();
        assert_eq!(j["budget"], "result-bytes");
        assert!(j["error"].is_string(), "{j}");
        assert!(j.get("commit").is_none(), "{j}");
    }
    assert_eq!(ds.store.head_commit().seq, head);
    assert!(ds.store.snapshot().is_empty());
}

#[tokio::test]
async fn estimates_do_not_parse_or_publish_and_real_bulk_previews_are_capped() {
    let dir = tempfile::tempdir().unwrap();
    let mut st = AppState::new(
        dir.path(),
        StoreOptions {
            bulk_threshold: 0,
            ..Default::default()
        },
        Duration::from_secs(30),
    )
    .unwrap();
    st.max_bulk_preview_quads = 1;
    let st = Arc::new(st);
    st.attach("d", DbType::Persistent, None).unwrap();
    let app = router(st.clone());
    for path in ["/d/data", "/d/upload"] {
        let response = call(
            &app,
            "POST",
            &format!("{path}?dryRun=estimate"),
            &[("content-type", NQ)],
            "invalid",
        )
        .await;
        assert_eq!(response.status, StatusCode::OK, "{}", response.text());
        assert_eq!(response.json()["estimatedQuads"], 1);
    }
    let data = "<urn:a> <urn:p> <urn:b> .\n".repeat(16);
    let response = call(
        &app,
        "POST",
        "/d/data?dryRun=true",
        &[("content-type", NQ)],
        &data,
    )
    .await;
    assert_eq!(
        response.status,
        StatusCode::PAYLOAD_TOO_LARGE,
        "{}",
        response.text()
    );
    assert_eq!(response.json()["code"], "preview-too-large");
    assert!(st.get("d").unwrap().store.snapshot().is_empty());
}

#[tokio::test]
async fn read_only_preview_opt_in_never_admits_an_update() {
    let dir = tempfile::tempdir().unwrap();
    let mut st =
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
    st.read_only = true;
    st.allow_dry_runs = true;
    let st = Arc::new(st);
    st.attach("d", DbType::Persistent, None).unwrap();
    let app = router(st.clone());
    let insert = "INSERT DATA { <urn:a> <urn:p> 1 }";
    for (uri, expected) in [
        ("/d/update?dryRun=true", StatusCode::OK),
        ("/d/update?dryRun=false", StatusCode::CONFLICT),
        ("/d/update", StatusCode::CONFLICT),
    ] {
        let r = call(&app, "POST", uri, &[("content-type", UPDATE)], insert).await;
        assert_eq!(r.status, expected);
        assert!(st.get("d").unwrap().store.snapshot().is_empty());
    }
}

/// A read-only server with dry runs previews a stored update and refuses to run it.
#[tokio::test]
async fn read_only_servers_preview_stored_updates_only_when_allowed() {
    for allowed in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let mut st =
            AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
        st.read_only = true;
        st.allow_dry_runs = allowed;
        let st = Arc::new(st);
        st.attach("d", DbType::Persistent, None).unwrap();
        let add = r#"{"kind":"update","query":"INSERT DATA { <urn:a> <urn:p> 1 }"}"#;
        st.get("d")
            .unwrap()
            .dataset
            .queries()
            .put(
                "add",
                serde_json::from_str(add).unwrap(),
                Default::default(),
            )
            .unwrap();
        let app = router(st.clone());
        let json = &[("content-type", "application/json")];
        let dry = call(
            &app,
            "POST",
            "/api/v1/datasets/d/stored-queries/add/run?dryRun=true",
            json,
            "{}",
        )
        .await;
        let wet = call(
            &app,
            "POST",
            "/api/v1/datasets/d/stored-queries/add/run",
            json,
            "{}",
        )
        .await;
        assert_eq!(wet.status, StatusCode::CONFLICT, "{}", wet.text());
        if allowed {
            assert_eq!(dry.status, StatusCode::OK, "{}", dry.text());
            assert_eq!(dry.json()["commit"]["inserted"], 1);
        } else {
            assert_eq!(dry.status, StatusCode::CONFLICT, "{}", dry.text());
        }
        assert!(st.get("d").unwrap().store.snapshot().is_empty());
    }
}

#[tokio::test]
async fn read_only_servers_refuse_dry_runs() {
    let dir = tempfile::tempdir().unwrap();
    let mut st =
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
    st.read_only = true;
    let st = Arc::new(st);
    st.attach("d", DbType::Persistent, None).unwrap();
    let review = Review::of(&st.get("d").unwrap());
    let app = router(st);
    let insert = "INSERT DATA { <urn:a> <urn:p> 1 }";
    let denied = review.apply(&app, "d", insert).await;
    assert_eq!(denied.status, StatusCode::CONFLICT);
    let envelope = preview_body(insert);
    for (uri, ct, body) in [
        ("/d/update?dryRun=true", UPDATE, insert),
        ("/d/update", UPDATE_PREVIEW, envelope.as_str()),
    ] {
        let r = call(&app, "POST", uri, &[("content-type", ct)], body).await;
        assert_eq!(r.status, StatusCode::CONFLICT);
        assert!(r.header("sparkles-dry-run").is_none());
    }
}

#[cfg(feature = "shacl")]
#[tokio::test]
async fn validation_is_reported_and_the_guard_left_alone() {
    let s = server();
    let shapes = r#"@prefix sh: <http://www.w3.org/ns/shacl#> . @prefix ex: <http://ex.org/> .
ex:PersonShape a sh:NodeShape ; sh:targetClass ex:Person ;
  sh:property [ sh:path ex:name ; sh:minCount 1 ] ."#;
    for mode in ["reject", "warn"] {
        let cfg = json!({ "mode": mode, "shapes": { "inline": shapes, "format": "text/turtle" } });
        let r = call(
            &s.app,
            "PUT",
            "/api/v1/datasets/d/settings/validation",
            &[("content-type", "application/json")],
            &cfg.to_string(),
        )
        .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        let status = || async {
            let mut j = call(
                &s.app,
                "GET",
                "/api/v1/datasets/d/settings/validation",
                &[],
                "",
            )
            .await
            .json();
            j["status"]
                .as_object_mut()
                .unwrap()
                .remove("lastFullMillis");
            j
        };
        let before = status().await;
        let bad = "INSERT DATA { <http://ex.org/x> a <http://ex.org/Person> }";
        let r = call(
            &s.app,
            "POST",
            "/d/update",
            &[
                ("content-type", UPDATE_PREVIEW),
                ("accept", "application/json"),
            ],
            &preview_body(bad),
        )
        .await;
        assert_eq!(r.header("sparkles-dry-run").as_deref(), Some("true"));
        let j = r.json();
        if mode == "reject" {
            assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{j}");
            assert_eq!(
                r.header("sparkles-dry-run-outcome").as_deref(),
                Some("rejected")
            );
            assert_eq!(j["outcome"], "rejected");
            assert_eq!(j["validation"]["status"], "rejected");
            assert!(j["error"].as_str().unwrap().contains("blocking result"));
            assert_eq!(j["commit"]["inserted"], 1);
        } else {
            assert_eq!(r.status, StatusCode::OK, "{j}");
            assert_eq!(j["validation"]["status"], "warned");
        }
        assert!(
            r.header("sparkles-validation")
                .unwrap()
                .starts_with(&format!(
                    "status={}",
                    if mode == "reject" {
                        "rejected"
                    } else {
                        "warned"
                    }
                ))
        );
        assert_eq!(status().await, before);
        if mode == "reject" {
            let denied = Review::of(&s.ds()).apply(&s.app, "d", bad).await;
            assert_eq!(
                denied.status,
                StatusCode::UNPROCESSABLE_ENTITY,
                "{}",
                denied.text()
            );
            assert!(denied.header("sparkles-dry-run").is_none());
        }
        // the real write gets the summary the preview had
        let real = call(
            &s.app,
            "POST",
            "/d/update?receipt=true",
            &[("content-type", UPDATE)],
            bad,
        )
        .await;
        let mut want = real.json()["validation"].take();
        let mut got = j["validation"].clone();
        for x in [&mut want, &mut got] {
            if let Some(m) = x.as_object_mut() {
                m.remove("millis");
            }
        }
        assert_eq!(got, want);
        call(
            &s.app,
            "DELETE",
            "/api/v1/datasets/d/settings/validation",
            &[],
            "",
        )
        .await;
        call(
            &s.app,
            "POST",
            "/d/update",
            &[("content-type", UPDATE)],
            "DELETE WHERE { <http://ex.org/x> ?p ?o }",
        )
        .await;
    }
}

#[cfg(feature = "shacl")]
#[tokio::test]
async fn focused_preview_reports_all_remaining_findings_before_rollback() {
    let s = server();
    let shapes = r#"@prefix sh: <http://www.w3.org/ns/shacl#> .
        <urn:Person> sh:targetClass <urn:C> ;
            sh:property [ sh:path <urn:name> ; sh:minCount 1 ],
                        [ sh:path <urn:email> ; sh:minCount 1 ] ."#;
    let cfg = json!({"mode":"warn", "shapes":{"inline":shapes}});
    let r = call(
        &s.app,
        "PUT",
        "/api/v1/datasets/d/settings/validation",
        &[("content-type", "application/json")],
        &cfg.to_string(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let before = s.head();
    let preview = json!({"previewUpdate":r#"INSERT DATA { <urn:a> a <urn:C> ; <urn:name> "A" . <urn:b> a <urn:C> }"#,
        "focus":["<urn:a>", "<urn:b>"]});
    let r = call(
        &s.app,
        "POST",
        "/d/update",
        &[("content-type", UPDATE_PREVIEW)],
        &preview.to_string(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    let report = &j["validation"]["focused"];
    assert_eq!(report["nodes"].as_array().unwrap().len(), 2);
    let results = report["results"].as_array().unwrap();
    assert_eq!(results.len(), 3, "{j}");
    assert_eq!(
        results
            .iter()
            .filter(|v| v["focusNode"]["value"] == "urn:a")
            .count(),
        1
    );
    assert_eq!(before, s.head());
}

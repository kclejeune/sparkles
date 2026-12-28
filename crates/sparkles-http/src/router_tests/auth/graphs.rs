//! Graph-level grants and endpoint permissions (C12): a matrix of principals, graphs
//! and endpoints over a dataset with a default graph and three named graphs.

use super::*;
pub(crate) use crate::auth_test_support::graphs_fixture::{DATA, users};
use sparkles_runtime::auth::config::FileConfig;

fn server() -> AuthServer {
    // persistent, so that diffs can read past commits
    let s = build_with_dataset(
        users(),
        "graphs",
        DbType::Persistent,
        DATA,
        oxrdfio::RdfFormat::TriG,
    );
    #[cfg(feature = "text")]
    s.state
        .get("graphs")
        .unwrap()
        .store
        .enable_text(sparkles::text::TextConfig::default())
        .unwrap();
    s
}

/// The values of the first column of a SELECT, sorted (`-` for unbound).
async fn column(app: &Router, user: &str, q: &str) -> Result<Vec<String>, (StatusCode, String)> {
    sparql_csv_rows(app, "graphs", user, q).await
}

const GRAPHS_Q: &str = "SELECT ?g { GRAPH ?g { } }";

#[tokio::test]
async fn graph_scope_pins_union_graph_visibility_at_the_same_commit() {
    let s = server();
    let uri = "/graphs/sparql?default-graph-uri=urn:x-arq:UnionGraph";
    let query = "SELECT ?s WHERE { ?s ?p ?o }";
    let full = sparql_post_json(&s.app, uri, "gfull", query).await;
    let limited = sparql_post_json(&s.app, uri, "gra", query).await;
    assert_eq!(full.status, StatusCode::OK, "{}", full.text());
    assert_eq!(limited.status, StatusCode::OK, "{}", limited.text());
    assert_eq!(
        full.headers["sparkles-commit"],
        limited.headers["sparkles-commit"]
    );
    assert_ne!(
        full.headers["sparkles-graph-scope"],
        limited.headers["sparkles-graph-scope"]
    );
}

#[tokio::test]
async fn queries_see_the_graphs_of_the_grants() {
    let s = server();
    let all = ["http://ex/a/1", "http://ex/a/2", "http://ex/b/1"];
    assert_eq!(column(&s.app, "gfull", GRAPHS_Q).await.unwrap(), all);
    assert_eq!(
        column(&s.app, "gra", GRAPHS_Q).await.unwrap(),
        ["http://ex/a/1", "http://ex/a/2"]
    );
    assert_eq!(
        column(&s.app, "grad", GRAPHS_Q).await.unwrap(),
        ["http://ex/a/1", "http://ex/a/2"]
    );
    // the query endpoint is not among gep's
    let (st, body) = column(&s.app, "gep", GRAPHS_Q).await.unwrap_err();
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert!(
        body.contains("the query endpoint of /graphs is not allowed"),
        "{body}"
    );
    assert_eq!(column(&s.app, "gmix", GRAPHS_Q).await.unwrap(), all);
    // the default graph, counts over every graph, paths and FROM of a hidden graph
    let cases: [(&str, [&[&str]; 3]); 6] = [
        (
            "SELECT ?s { ?s ?p ?o }",
            [&["http://ex/d"], &[], &["http://ex/d"]],
        ),
        (
            "SELECT (COUNT(*) AS ?n) { GRAPH ?g { ?s ?p ?o } }",
            [&["6"], &["3"], &["3"]],
        ),
        (
            "SELECT (COUNT(*) AS ?n) { GRAPH <urn:x-arq:UnionGraph> { ?s ?p ?o } }",
            [&["6"], &["3"], &["3"]],
        ),
        (
            "SELECT ?o { GRAPH ?g { <http://ex/b1> <http://ex/q>+ ?o } }",
            [&["http://ex/a1", "http://ex/b1"], &[], &[]],
        ),
        (
            "SELECT ?s FROM <http://ex/b/1> { ?s ?p ?o }",
            [&["http://ex/a1", "http://ex/b1", "http://ex/b1"], &[], &[]],
        ),
        (
            "SELECT ?x { GRAPH <http://ex/b/1> { } BIND(1 AS ?x) }",
            [&["1"], &[], &[]],
        ),
    ];
    for (q, want) in cases {
        for (user, want) in ["gfull", "gra", "grad"].into_iter().zip(want) {
            let got = column(&s.app, user, q).await.unwrap();
            let mut want: Vec<String> = want.iter().map(|w| w.to_string()).collect();
            want.sort();
            assert_eq!(got, want, "{user}: {q}");
        }
    }
}

#[tokio::test]
async fn the_result_cache_keeps_views_apart() {
    let s = server();
    let q = "SELECT ?s { GRAPH ?g { ?s <http://ex/p> ?o } }";
    let full = column(&s.app, "gfull", q).await.unwrap();
    assert_eq!(full.len(), 3);
    assert_eq!(
        column(&s.app, "gra", q).await.unwrap(),
        ["http://ex/a1", "http://ex/a2"]
    );
    assert_eq!(column(&s.app, "gfull", q).await.unwrap(), full);
}

#[tokio::test]
async fn graph_store_reads_hide_graphs_like_missing_ones() {
    let s = server();
    let get = |u: &'static str, user: &'static str| {
        let app = s.app.clone();
        async move {
            call(
                &app,
                "GET",
                u,
                &[
                    ("authorization", &b(user)),
                    ("accept", "application/n-quads"),
                ],
                "",
            )
            .await
        }
    };
    // a hidden graph and a missing one: identical 404s
    let hidden = get("/graphs/get?graph=http%3A%2F%2Fex%2Fb%2F1", "gra").await;
    let missing = get("/graphs/get?graph=http%3A%2F%2Fex%2Fb%2F9", "gra").await;
    assert_eq!(hidden.status, StatusCode::NOT_FOUND);
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    assert_eq!(
        hidden.err()["error"]
            .as_str()
            .unwrap()
            .replace("b/1", "b/9"),
        missing.err()["error"]
    );
    let r = get("/graphs/get?default", "gra").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let r = get("/graphs/get?graph=http%3A%2F%2Fex%2Fa%2F1", "gra").await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.text().contains("alpha fox"));
    // the whole dataset: the visible graphs' quads only
    let r = get("/graphs/get", "gra").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let text = r.text();
    assert!(
        text.contains("alpha fox") && text.contains("alpha two"),
        "{text}"
    );
    assert!(
        !text.contains("secret") && !text.contains("default fox"),
        "{text}"
    );
    let full = get("/graphs/get", "gfull").await.text();
    assert!(full.contains("secret") && full.contains("default fox"));
    // gep may read every graph through the Graph Store
    let r = get("/graphs/data", "gep").await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.text().contains("secret"));
    // gmix sees one graph there
    let r = get("/graphs/get", "gmix").await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.text().contains("alpha fox") && !r.text().contains("alpha two"));
}

#[tokio::test]
async fn updates_write_only_the_write_graphs() {
    let s = server();
    let up = |u: &str| format!("PREFIX ex: <http://ex/> {u}");
    let r = update_as(
        &s.app,
        "graphs",
        &b("grad"),
        &up("INSERT DATA { GRAPH <http://ex/a/1> { ex:n ex:p 1 } }"),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let start = head(&s.state, "graphs");
    for u in [
        "INSERT DATA { GRAPH <http://ex/a/2> { ex:n ex:p 1 } }",
        "INSERT DATA { ex:n ex:p 1 }",
        "INSERT { GRAPH ?g { ex:n ex:p 1 } } WHERE { BIND(<http://ex/b/1> AS ?g) }",
        "DELETE WHERE { GRAPH ?g { ?s ?p ?o } }",
        "CLEAR ALL",
        "DROP GRAPH <http://ex/b/1>",
        "COPY <http://ex/a/1> TO <http://ex/a/2>",
    ] {
        let r = update_as(&s.app, "graphs", &b("grad"), &up(u)).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{u}: {}", r.text());
    }
    // a quad that exists and one that does not: the same refusal
    let a = update_as(
        &s.app,
        "graphs",
        &b("grad"),
        &up("DELETE DATA { GRAPH <http://ex/b/1> { ex:b1 ex:p \"secret fox\" } }"),
    )
    .await;
    let z = update_as(
        &s.app,
        "graphs",
        &b("grad"),
        &up("DELETE DATA { GRAPH <http://ex/b/1> { ex:zz ex:p \"none\" } }"),
    )
    .await;
    assert_eq!(a.status, StatusCode::FORBIDDEN);
    assert_eq!(a.err(), z.err());
    assert_eq!(head(&s.state, "graphs"), start);
    // the receipt leaves out the counts of the whole dataset
    let r = call(
        &s.app,
        "POST",
        "/graphs/update?receipt=true",
        &[
            ("authorization", &b("grad")),
            ("content-type", "application/sparql-update"),
        ],
        &up("INSERT DATA { GRAPH <http://ex/a/1> { ex:n2 ex:p 2 } }"),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert!(j["commit"]["seq"].is_u64(), "{j}");
    assert!(j["commit"].get("quads").is_none(), "{j}");
    // read-only principals cannot update at all
    let r = update_as(
        &s.app,
        "graphs",
        &b("gra"),
        &up("INSERT DATA { ex:n ex:p 1 }"),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(r.err()["error"], "write access to /graphs required");
}

/// RDF Patch (F10 P13): write access to the rows' graphs, no prefix rows for a limited
/// caller, and the endpoint name `patch`.
#[tokio::test]
async fn patches_write_only_the_write_graphs() {
    let s = server();
    let send = |user: &'static str, body: &'static str| {
        let app = s.app.clone();
        async move {
            call(
                &app,
                "POST",
                "/graphs/patch",
                &[
                    ("authorization", &b(user)),
                    ("content-type", "application/rdf-patch"),
                ],
                body,
            )
            .await
        }
    };
    let r = send("grad", "A <http://ex/n> <http://ex/p> 1 <http://ex/a/1> .").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let start = head(&s.state, "graphs");
    for body in [
        "A <http://ex/n> <http://ex/p> 1 <http://ex/a/2> .",
        "A <http://ex/n> <http://ex/p> 1 .",
        "D <http://ex/b1> <http://ex/p> \"secret fox\" <http://ex/b/1> .",
        "D <http://ex/zz> <http://ex/p> \"none\" <http://ex/b/1> .",
        "PA \"ex\" <http://ex/> .",
    ] {
        let r = send("grad", body).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{body}: {}", r.text());
    }
    assert_eq!(head(&s.state, "graphs"), start);
    for user in ["gra", "gupd"] {
        let r = send(user, "A <http://ex/n> <http://ex/p> 1 <http://ex/a/1> .").await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{user}: {}", r.text());
    }
    // the dataset URL dispatches a patch under the same endpoint name
    let r = call(
        &s.app,
        "POST",
        "/graphs",
        &[
            ("authorization", &b("gupd")),
            ("content-type", "application/rdf-patch"),
        ],
        "A <http://ex/n> <http://ex/p> 1 <http://ex/a/1> .",
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    let r = send("gfull", "PA \"ex\" <http://ex/> .").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
}

#[tokio::test]
async fn strict_authoring_patch_keeps_graph_and_endpoint_grants() {
    let s = server();
    let source_id = s.state.get("graphs").unwrap().store.dataset_id();
    for dry in [false, true] {
        for (user, body, allowed) in [
            (
                "grad",
                "A <http://ex/strict> <http://ex/p> 1 <http://ex/a/1> .",
                true,
            ),
            (
                "grad",
                "A <http://ex/strict> <http://ex/p> 1 <http://ex/b/1> .",
                false,
            ),
            (
                "gupd",
                "A <http://ex/strict> <http://ex/p> 1 <http://ex/a/1> .",
                false,
            ),
        ] {
            let before = head(&s.state, "graphs");
            let uri =
                format!("/graphs/patch?expect=urn:uuid:{source_id}%23commit:{before}&dryRun={dry}");
            let r = call(
                &s.app,
                "POST",
                &uri,
                &[
                    ("authorization", &b(user)),
                    ("content-type", "application/rdf-patch"),
                ],
                body,
            )
            .await;
            assert_eq!(
                r.status,
                if allowed {
                    StatusCode::OK
                } else {
                    StatusCode::FORBIDDEN
                },
                "{user}: {}",
                r.text()
            );
            if dry || !allowed {
                assert_eq!(head(&s.state, "graphs"), before);
            }
        }
    }
}

#[tokio::test]
async fn graph_store_writes_check_the_target_first() {
    let s = server();
    let send = |method: &'static str, uri: &'static str, ct: &'static str, body: &'static str| {
        let app = s.app.clone();
        async move {
            call(
                &app,
                method,
                uri,
                &[("authorization", &b("grad")), ("content-type", ct)],
                body,
            )
            .await
        }
    };
    let ttl = "<http://ex/n> <http://ex/p> 1 .";
    let r = send(
        "PUT",
        "/graphs/data?graph=http%3A%2F%2Fex%2Fa%2F1",
        "text/turtle",
        ttl,
    )
    .await;
    assert!(r.status.is_success(), "{}", r.text());
    let start = head(&s.state, "graphs");
    // hidden or read-only targets, and the whole dataset
    for (m, u) in [
        ("PUT", "/graphs/data?graph=http%3A%2F%2Fex%2Fb%2F1"),
        ("POST", "/graphs/data?graph=http%3A%2F%2Fex%2Fa%2F2"),
        ("PUT", "/graphs/data?default"),
        ("PUT", "/graphs/data"),
        ("DELETE", "/graphs/data"),
    ] {
        let r = send(m, u, "text/turtle", ttl).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{m} {u}: {}", r.text());
    }
    // deleting a hidden graph and a missing one: identical refusals
    let a = send(
        "DELETE",
        "/graphs/data?graph=http%3A%2F%2Fex%2Fb%2F1",
        "text/turtle",
        "",
    )
    .await;
    let z = send(
        "DELETE",
        "/graphs/data?graph=http%3A%2F%2Fex%2Fb%2F9",
        "text/turtle",
        "",
    )
    .await;
    assert_eq!(a.status, StatusCode::FORBIDDEN);
    assert_eq!(
        a.err()["error"].as_str().unwrap().replace("b/1", "b/9"),
        z.err()["error"]
    );
    // quads posted to the dataset: each one is checked
    let nq = "<http://ex/n> <http://ex/p> \"3\" <http://ex/a/1> .\n<http://ex/n> <http://ex/p> \"4\" <http://ex/b/1> .\n";
    let r = send("POST", "/graphs/data", "application/n-quads", nq).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    assert_eq!(head(&s.state, "graphs"), start);
    let ok = "<http://ex/n> <http://ex/p> \"3\" <http://ex/a/1> .\n";
    let r = send("POST", "/graphs/data", "application/n-quads", ok).await;
    assert!(r.status.is_success(), "{}", r.text());
}

#[tokio::test]
async fn routes_that_cover_every_graph_refuse_a_limited_view() {
    let s = server();
    let get = |u: &'static str, user: &'static str| {
        let app = s.app.clone();
        async move { call(&app, "GET", u, &[("authorization", &b(user))], "").await }
    };
    for u in [
        "/$/stats/graphs",
        "/api/v1/datasets/graphs/indexes/text",
        "/api/v1/datasets/graphs/reasoning",
        "/api/v1/datasets/graphs/settings/retention",
    ] {
        let r = get(u, "gra").await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{u}: {}", r.text());
        assert!(
            r.err()["error"]
                .as_str()
                .unwrap()
                .contains("your access is limited to some graphs")
        );
        assert_ne!(get(u, "gfull").await.status, StatusCode::FORBIDDEN, "{u}");
    }
    let r = call(
        &s.app,
        "POST",
        "/graphs/shacl",
        &[
            ("authorization", &b("gra")),
            ("content-type", "text/turtle"),
        ],
        "",
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    // the focus-set and stored-shape forms of spec U07 §11.3 are refused the same way
    for u in [
        "/graphs/shacl?shapes=guard&target=http%3A%2F%2Fex%2Fa",
        "/graphs/shacl?target=http%3A%2F%2Fex%2Fa&target=http%3A%2F%2Fex%2Fb",
        "/graphs/shacl?shapes=http%3A%2F%2Fex%2Fa%2Fshapes",
        "/graphs/shacl?storedBlankNodes=true&target=_:b1",
        "/api/v1/datasets/graphs/validation/shex?schema=guard&node=%3Chttp%3A%2F%2Fex%2Fa%3E",
    ] {
        let r = call(
            &s.app,
            "POST",
            u,
            &[
                ("authorization", &b("gra")),
                ("content-type", "application/x-www-form-urlencoded"),
            ],
            "",
        )
        .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{u}: {}", r.text());
    }
    // the dataset's description leaves out its size
    let r = get("/$/datasets/graphs", "gra").await.json();
    assert_eq!(r["quads"], 3, "{r}");
    assert_eq!(r["graphs"], "limited");
    let r = get("/$/datasets/graphs", "gfull").await.json();
    assert!(r["quads"].is_u64(), "{r}");
    // commits without counts
    let r = get("/api/v1/datasets/graphs/commits", "gra").await.json();
    assert!(r["commits"][0]["seq"].is_u64(), "{r}");
    for field in ["quads", "inserted", "deleted", "exact"] {
        assert!(r["commits"][0].get(field).is_none(), "{field}: {r}");
    }
    let page: sparkles_client::CommitList = serde_json::from_value(r).unwrap();
    let commit = &page.commits[0];
    assert_eq!(commit.quads, None);
    assert_eq!(commit.inserted, None);
    assert_eq!(commit.deleted, None);
    assert_eq!(commit.exact, None);
    let r = get("/api/v1/datasets/graphs/commits", "gfull").await.json();
    assert!(r["commits"][0]["quads"].is_u64(), "{r}");
    let page: sparkles_client::CommitList = serde_json::from_value(r).unwrap();
    assert!(page.commits[0].quads.is_some());
    assert!(page.commits[0].inserted.is_some());
    assert!(page.commits[0].deleted.is_some());
    assert!(page.commits[0].exact.is_some());
}

#[tokio::test]
async fn schema_explain_text_and_diff_cover_the_view() {
    let s = server();
    let get = |u: String, user: &'static str| {
        let app = s.app.clone();
        async move { call(&app, "GET", &u, &[("authorization", &b(user))], "").await }
    };
    // schema: the triples of the visible graphs
    let r = get("/api/v1/datasets/graphs/schema?graph=union".into(), "gra").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["totals"]["triples"], 3);
    let r = get("/api/v1/datasets/graphs/schema?graph=union".into(), "gfull").await;
    assert_eq!(r.json()["totals"]["triples"], 7);
    // a hidden graph is missing
    let r = get(
        "/api/v1/datasets/graphs/schema?graph=http%3A%2F%2Fex%2Fb%2F1".into(),
        "gra",
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    // explain: no estimates from statistics of every graph
    let r = get(
        format!(
            "/api/v1/datasets/graphs/sparql/plan?query={}",
            enc("SELECT (COUNT(*) AS ?n) { GRAPH ?g { ?s ?p ?o } }")
        ),
        "gra",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert_eq!(j["plan"]["estimatedRows"], -1.0, "{j}");
    // full-text search: hits of the visible graphs
    #[cfg(feature = "text")]
    {
        let hits = |r: R| {
            let mut v: Vec<String> = r.json()["hits"]
                .as_array()
                .unwrap()
                .iter()
                .map(|h| h["s"]["value"].as_str().unwrap().to_string())
                .collect();
            v.sort();
            v
        };
        // the default graph, then one named graph
        assert_eq!(
            hits(get("/api/v1/datasets/graphs/search/text?q=fox".into(), "gfull").await),
            ["http://ex/d"]
        );
        assert!(
            hits(get("/api/v1/datasets/graphs/search/text?q=fox".into(), "gra").await).is_empty()
        );
        assert_eq!(
            hits(get("/api/v1/datasets/graphs/search/text?q=fox".into(), "grad").await),
            ["http://ex/d"]
        );
        let b1 = "/api/v1/datasets/graphs/search/text?q=fox&graph=http%3A%2F%2Fex%2Fb%2F1";
        assert_eq!(hits(get(b1.into(), "gfull").await), ["http://ex/b1"]);
        assert!(hits(get(b1.into(), "gra").await).is_empty());
        // text:query in every graph
        let q = "SELECT ?s { GRAPH ?g { ?s <http://jena.apache.org/text#query> \"fox\" } }";
        assert_eq!(
            column(&s.app, "gfull", q).await.unwrap(),
            ["http://ex/a1", "http://ex/b1"]
        );
        assert_eq!(column(&s.app, "gra", q).await.unwrap(), ["http://ex/a1"]);
    }
    // diff: the changes of the visible graphs
    let up = "INSERT DATA { GRAPH <http://ex/b/1> { <http://ex/x> <http://ex/p> 1 } \
              GRAPH <http://ex/a/2> { <http://ex/x> <http://ex/p> 2 } }";
    assert_eq!(
        update_as(&s.app, "graphs", &b("gfull"), up).await.status,
        StatusCode::OK
    );
    let d = get("/api/v1/datasets/graphs/diff?quads=true".into(), "gra")
        .await
        .json();
    assert_eq!(d["added"], 1, "{d}");
    assert!(d.get("logChanges").is_none(), "{d}");
    assert!(d["to"]["commit"].get("quads").is_none(), "{d}");
    let d = get("/api/v1/datasets/graphs/diff?quads=true".into(), "gfull")
        .await
        .json();
    assert_eq!(d["added"], 2, "{d}");
    // the same diff as RDF Patch
    let patch = get("/api/v1/datasets/graphs/diff?format=patch".into(), "gra").await;
    assert_eq!(patch.status, StatusCode::OK, "{}", patch.text());
    let text = patch.text();
    assert!(
        text.contains("<http://ex/a/2>") && !text.contains("<http://ex/b/1>"),
        "{text}"
    );
    assert!(
        get("/api/v1/datasets/graphs/diff?format=patch".into(), "gfull")
            .await
            .text()
            .contains("<http://ex/b/1>")
    );
    // the change feed after the load: the visible changes, without the commits' counts
    let feed = get("/api/v1/datasets/graphs/change-feed?after=1".into(), "gra").await;
    assert_eq!(feed.status, StatusCode::OK, "{}", feed.text());
    let f = feed.json();
    let c = &f["commits"][0];
    assert_eq!(c["added"], 1, "{f}");
    assert!(c["commit"].get("quads").is_none(), "{f}");
    let changes = c["changes"].to_string();
    assert!(
        changes.contains("ex/a/2") && !changes.contains("ex/b/1"),
        "{f}"
    );
    let f = get(
        "/api/v1/datasets/graphs/change-feed?after=1".into(),
        "gfull",
    )
    .await
    .json();
    assert_eq!(f["commits"][0]["added"], 2, "{f}");
    assert!(f["commits"][0]["commit"]["quads"].is_u64(), "{f}");
    let patch = get(
        "/api/v1/datasets/graphs/change-feed?after=1&format=patch".into(),
        "gra",
    )
    .await
    .text();
    assert!(
        patch.contains("<http://ex/a/2>") && !patch.contains("<http://ex/b/1>"),
        "{patch}"
    );
    // a commit of hidden graphs only is listed, with no changes
    let up = "INSERT DATA { GRAPH <http://ex/b/1> { <http://ex/y> <http://ex/p> 3 } }";
    assert_eq!(
        update_as(&s.app, "graphs", &b("gfull"), up).await.status,
        StatusCode::OK
    );
    let f = get("/api/v1/datasets/graphs/change-feed?after=2".into(), "gra")
        .await
        .json();
    assert_eq!(f["commits"][0]["added"], 0, "{f}");
    assert_eq!(f["commits"][0]["changes"], serde_json::json!([]), "{f}");
}

/// The feed of one graph, periods and states rebuilt from the change log keep to the
/// graphs that the caller reads, and answer for a hidden graph as for an absent one.
#[tokio::test]
async fn history_from_the_change_log_keeps_to_the_view() {
    let s = server();
    let ds = s.state.get("graphs").unwrap();
    for up in [
        "INSERT DATA { GRAPH <http://ex/b/1> { <http://ex/x> <http://ex/p> 1 } \
         GRAPH <http://ex/a/2> { <http://ex/x> <http://ex/p> 2 } }",
        "INSERT DATA { GRAPH <http://ex/b/1> { <http://ex/y> <http://ex/p> 3 } }",
        "DELETE DATA { GRAPH <http://ex/b/1> { <http://ex/x> <http://ex/p> 1 } \
         GRAPH <http://ex/a/2> { <http://ex/x> <http://ex/p> 2 } }",
    ] {
        assert_eq!(
            update_as(&s.app, "graphs", &b("gfull"), up).await.status,
            StatusCode::OK
        );
    }
    let get = |u: String, user: &'static str| {
        let app = s.app.clone();
        async move { call(&app, "GET", &u, &[("authorization", &b(user))], "").await }
    };
    let (hidden, absent) = ("http://ex/b/1", "http://ex/zzz");
    for compacted in [false, true] {
        if compacted {
            ds.store.compact().unwrap();
            let kept = ds.store.history().reconstructable;
            assert!(!kept.iter().any(|&(a, b)| (a..=b).contains(&2)), "{kept:?}");
        }
        // one graph's feed
        let feed = |g: &str| {
            format!(
                "/api/v1/datasets/graphs/change-feed?after=1&graph={}",
                enc(g)
            )
        };
        let f = get(feed("http://ex/a/2"), "gra").await.json();
        let seqs: Vec<_> = f["commits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["commit"]["seq"].as_u64().unwrap())
            .collect();
        assert_eq!(seqs, [2, 4], "{f}");
        assert!(f["commits"][0]["commit"].get("quads").is_none(), "{f}");
        // The head's counts cover the hidden graphs, also on a page that lists nothing.
        let counts = [
            "inserted",
            "deleted",
            "quads",
            "exact",
            "digest",
            "defaultGraph",
        ];
        for (uri, commits) in [
            (feed("http://ex/a/2"), 2),
            (feed("http://ex/zzz"), 0),
            (feed(hidden), 0),
            ("/api/v1/datasets/graphs/change-feed?after=4".into(), 0),
            // the feed of every graph lists commit 3, whose changes are all hidden
            ("/api/v1/datasets/graphs/change-feed?after=1".into(), 3),
        ] {
            let page = get(uri.clone(), "gra").await.json();
            assert_eq!(page["head"]["seq"], 4, "{uri}: {page}");
            assert_eq!(
                page["commits"].as_array().unwrap().len(),
                commits,
                "{uri}: {page}"
            );
            for name in counts {
                assert!(page["head"].get(name).is_none(), "{uri}: {name} in {page}");
                for c in page["commits"].as_array().unwrap() {
                    assert!(c["commit"].get(name).is_none(), "{uri}: {name} in {page}");
                }
            }
            let full = get(uri.clone(), "gfull").await.json();
            assert!(full["head"].get("quads").is_some(), "{uri}: {full}");
        }
        let of = |g: &'static str, user: &'static str| {
            let r = get(feed(g), user);
            async move {
                let r = r.await;
                assert_eq!(r.status, StatusCode::OK, "{}", r.text());
                r.text().replace(g, "G")
            }
        };
        assert_eq!(of(hidden, "gra").await, of(absent, "gra").await);
        assert_ne!(of(hidden, "gfull").await, of(absent, "gfull").await);
        // periods
        let periods = |g: &str| {
            format!(
                "/api/v1/datasets/graphs/changes?periods=true&graph={}",
                enc(g)
            )
        };
        let j = get(periods("http://ex/a/2"), "gra").await.json();
        // besides the quad of the graph that commit 1 loaded
        let bounds: Vec<_> = j["periods"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| (p["from"].as_u64(), p["to"].as_u64()))
            .collect();
        assert_eq!(bounds.len(), 2, "{j}");
        assert!(bounds.contains(&(Some(2), Some(3))), "{j}");
        let of = |g: &'static str| {
            let r = get(periods(g), "gra");
            async move { r.await.text() }
        };
        assert_eq!(of(hidden).await, of(absent).await);
        let all = get("/api/v1/datasets/graphs/changes?periods=true".into(), "gra")
            .await
            .text();
        assert!(all.contains("ex/a/2") && !all.contains("ex/b/1"), "{all}");
        let q = "PREFIX hist: <urn:x-sparkles:history#> SELECT ?g { SERVICE hist:periods { \
                 << ?s ?p ?o >> hist:graph ?g } FILTER(BOUND(?g)) }";
        let seen = column(&s.app, "gra", q).await.unwrap();
        assert!(
            !seen.is_empty() && seen.iter().all(|g| !g.contains("ex/b")),
            "{seen:?}"
        );
        // the state at commit 2, which only the change log has after the compaction
        let at = |user: &'static str| {
            get(
                format!(
                    "/graphs/sparql?at=2&query={}",
                    enc("SELECT ?g ?s { GRAPH ?g { ?s ?p ?o } }")
                ),
                user,
            )
        };
        let r = at("gra").await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        assert!(
            r.text().contains("ex/a/2") && !r.text().contains("ex/b/1"),
            "{}",
            r.text()
        );
        assert!(at("gfull").await.text().contains("ex/b/1"));
        let export = get("/graphs/data?at=2".into(), "gra").await.text();
        assert!(
            export.contains(r"ex:a\/2") && !export.contains(r"ex:b\/1"),
            "{export}"
        );
    }
}

#[tokio::test]
async fn drafted_shapes_cover_the_view() {
    let s = server();
    let ds = s.state.datasets().get("graphs").cloned().unwrap();
    ds.store
        .load(&[Source::from_bytes(
            br#"@prefix ex: <http://ex/> .
<http://ex/a/1> { ex:a1 a ex:T . }
<http://ex/b/1> { ex:b1 a ex:T ; ex:hidden "secret" . }"#
                .to_vec(),
            oxrdfio::RdfFormat::TriG,
            None,
        )])
        .unwrap();
    let get = |u: &'static str, user: &'static str| {
        let app = s.app.clone();
        async move { call(&app, "GET", u, &[("authorization", &b(user))], "").await }
    };
    let r = get("/api/v1/datasets/graphs/schema/shapes?graph=union", "gra").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert_eq!(j["shapes"][0]["instances"], 1, "{j}");
    assert!(!j.to_string().contains("hidden"), "{j}");
    let j = get("/api/v1/datasets/graphs/schema/shapes?graph=union", "gfull")
        .await
        .json();
    assert_eq!(j["shapes"][0]["instances"], 2, "{j}");
    assert!(j.to_string().contains("hidden"), "{j}");
    let r = get(
        "/api/v1/datasets/graphs/schema/shapes?graph=http%3A%2F%2Fex%2Fb%2F1",
        "gra",
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    // a grant limited to the Graph Store reads does not reach the info endpoint
    let r = get("/api/v1/datasets/graphs/schema/shapes", "gep").await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
}

#[cfg(feature = "shacl")]
#[tokio::test]
async fn constraints_cover_the_view() {
    let s = server();
    let ds = s.state.datasets().get("graphs").cloned().unwrap();
    ds.store
        .load(&[Source::from_bytes(
            br#"@prefix ex: <http://ex/> . @prefix sh: <http://www.w3.org/ns/shacl#> .
<http://ex/a/shapes> { ex:S a sh:NodeShape ; sh:targetClass ex:T ;
    sh:property [ sh:path ex:p ; sh:maxCount 1 ] . }
<http://ex/b/shapes> { ex:H a sh:NodeShape ; sh:targetClass ex:Hidden ;
    sh:property [ sh:path ex:p ; sh:minCount 1 ] . }"#
                .to_vec(),
            oxrdfio::RdfFormat::TriG,
            None,
        )])
        .unwrap();
    let get = |u: &'static str, user: &'static str| {
        let app = s.app.clone();
        async move { call(&app, "GET", u, &[("authorization", &b(user))], "").await }
    };
    let a = "/api/v1/datasets/graphs/schema/constraints?shapes=http%3A%2F%2Fex%2Fa%2Fshapes";
    let hidden = "/api/v1/datasets/graphs/schema/constraints?shapes=http%3A%2F%2Fex%2Fb%2Fshapes";
    let r = get(a, "gra").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(
        r.json()["constraints"]["sources"][0]["classes"][0]["class"],
        "http://ex/T"
    );
    assert_eq!(get(hidden, "gra").await.status, StatusCode::NOT_FOUND);
    assert_eq!(get(hidden, "gfull").await.status, StatusCode::OK);

    // the guard's shapes reach only callers that may read its shapes graphs
    let cfg: sparkles_shacl::guard::ValidationConfig = serde_json::from_value(serde_json::json!({
        "mode": "warn", "shapes": { "graphs": ["http://ex/b/shapes"] }
    }))
    .unwrap();
    match sparkles_shacl::guard::set_config(&ds.store, Some(cfg)).unwrap() {
        sparkles_shacl::guard::SetOutcome::Installed(g, _) => {
            *ds.validation.write() = Some(sparkles_runtime::state::Validation::Shacl(g));
        }
        _ => panic!("guard not installed"),
    }
    let j = get("/api/v1/datasets/graphs/schema/constraints", "gfull")
        .await
        .json();
    assert_eq!(j["constraints"]["sources"][0]["kind"], "guard", "{j}");
    let r = get("/api/v1/datasets/graphs/schema/constraints", "gra").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert!(!r.text().contains("Hidden"), "{}", r.text());
    let r = get(
        "/api/v1/datasets/graphs/schema/constraints?shapes=guard",
        "gra",
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn stored_queries_run_on_the_view() {
    let s = server();
    let ds = s.state.datasets().get("graphs").cloned().unwrap();
    let def: sparkles::stored::Definition = serde_json::from_value(serde_json::json!({
        "query": "SELECT ?s WHERE { GRAPH ?g { ?s <http://ex/p> ?o FILTER(CONTAINS(?o, ?word)) } } ORDER BY ?s",
        "parameters": { "word": { "type": "string", "default": "fox" } }
    }))
    .unwrap();
    ds.queries
        .put(
            "foxes",
            def.clone(),
            sparkles::stored::Change::default(),
            sparkles::stored::Viewer::TRUSTED,
        )
        .unwrap();
    let get = |u: &'static str, user: &'static str| {
        let app = s.app.clone();
        async move {
            call(
                &app,
                "GET",
                u,
                &[("authorization", &b(user)), ("accept", "text/csv")],
                "",
            )
            .await
        }
    };
    let rows = |r: &R| -> Vec<String> { r.text().lines().skip(1).map(str::to_string).collect() };
    let r = get("/api/v1/datasets/graphs/stored-queries/foxes/run", "gfull").await;
    assert_eq!(rows(&r), ["http://ex/a1", "http://ex/b1"], "{}", r.text());
    // a reader of http://ex/a/* sees the foxes of those graphs only
    let r = get("/api/v1/datasets/graphs/stored-queries/foxes/run", "gra").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(rows(&r), ["http://ex/a1"]);
    // the definitions are dataset settings that a limited reader may list
    let r = get("/api/v1/datasets/graphs/stored-queries", "gra").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    // a grant limited to the Graph Store reads reaches no query
    let r = get("/api/v1/datasets/graphs/stored-queries/foxes/run", "gep").await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    // changing a definition needs admin
    let r = call(
        &s.app,
        "PUT",
        "/api/v1/datasets/graphs/stored-queries/foxes",
        &[
            ("authorization", &b("gfull")),
            ("content-type", "application/json"),
        ],
        &serde_json::to_string(&def).unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
}

#[tokio::test]
async fn endpoint_permissions() {
    let s = server();
    let get = |u: &'static str, user: &'static str| {
        let app = s.app.clone();
        async move { call(&app, "GET", u, &[("authorization", &b(user))], "").await }
    };
    assert_eq!(
        get("/graphs/get?default", "gep").await.status,
        StatusCode::OK
    );
    for u in [
        "/graphs/sparql?query=ASK%7B%7D",
        "/api/v1/datasets/graphs/schema",
        "/api/v1/datasets/graphs/diff",
        "/api/v1/datasets/graphs/change-feed",
    ] {
        let r = get(u, "gep").await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{u}");
        assert!(
            r.err()["error"]
                .as_str()
                .unwrap()
                .contains("endpoint of /graphs is not allowed")
        );
    }
    // other datasets stay hidden
    assert_eq!(
        get("/secret/sparql?query=ASK%7B%7D", "gep").await.status,
        StatusCode::NOT_FOUND
    );
    // the dataset is listed
    let r = get("/$/datasets", "gep").await.json();
    assert!(names(&r).contains(&"graphs".to_string()));
    // whoami names the limits, never the patterns
    let who = get("/api/v1/auth/me", "gep").await.json();
    assert_eq!(
        who["restricted"]["graphs"]["endpoints"],
        serde_json::json!(["gsp-r"])
    );
    assert_eq!(who["restricted"]["graphs"]["graphs"], false);
    let who = get("/api/v1/auth/me", "gra").await.json();
    assert_eq!(who["restricted"]["graphs"]["graphs"], true);
    assert!(!who.to_string().contains("ex/a"), "{who}");
    let who = get("/api/v1/auth/me", "gfull").await.json();
    assert!(who["restricted"].get("graphs").is_none(), "{who}");
}

#[test]
fn configurations_are_validated() {
    let base = r#"version = 1
[[users]]
name = "u"
password = "$argon2id$v=19$m=8,t=1,p=1$c2FsdHNhbHQ$aGFzaGhhc2hoYXNo"
[[users.grants]]
dataset = "ds"
"#;
    let parse = |grant: &str| FileConfig::parse(&format!("{base}{grant}"));
    assert!(parse(r#"level = "read""#).is_ok());
    assert!(parse("level = \"write\"\ngraphs = [\"http://ex/*\", \"default\"]").is_ok());
    for (bad, msg) in [
        (
            "level = \"admin\"\ngraphs = [\"http://ex/g\"]",
            "cannot be admin",
        ),
        ("level = \"read\"\ngraphs = []", "empty graphs list"),
        (
            "level = \"read\"\ngraphs = [\"urn:x-arq:UnionGraph\"]",
            "not a graph",
        ),
        ("level = \"read\"\ngraphs = [\"no iri\"]", "invalid graph"),
        (
            "level = \"read\"\nendpoints = [\"sparql\"]",
            "unknown endpoint",
        ),
        ("level = \"read\"\nendpoints = []", "empty endpoints list"),
        ("level = \"read\"\ncolour = \"red\"", "unknown field"),
    ] {
        let e = format!("{:#}", parse(bad).unwrap_err());
        assert!(e.contains(msg), "{bad}: {e}");
    }
    let cfg = parse("level = \"read\"\ngraphs = [\"*\"]").unwrap();
    assert!(
        cfg.warnings()
            .iter()
            .any(|w| w.contains("urn:x-sparkles:inferred")),
        "{:?}",
        cfg.warnings()
    );
}

#[tokio::test]
async fn reviewed_apply_requires_update_and_graph_permissions() {
    let s = server();
    let owner = s.state.get("graphs").unwrap().store.owner_dataset_id();
    let start = head(&s.state, "graphs");
    for (user, graph) in [("gep", "a"), ("gra", "a"), ("grad", "b")] {
        let update =
            format!("INSERT DATA {{ GRAPH <http://ex/{graph}/1> {{ <urn:n> <urn:p> 1 }} }}");
        let r = call(
            &s.app,
            "POST",
            "/graphs/update?receipt=true",
            &[
                ("authorization", &b(user)),
                ("content-type", "application/vnd.sparkles.update-apply+json"),
                ("if-match", &format!("W/\"{owner}:{start}:ttl\"")),
            ],
            &serde_json::json!({"applyUpdate": update, "datasetId": owner}).to_string(),
        )
        .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{user}: {}", r.text());
        assert_eq!(head(&s.state, "graphs"), start);
    }
}

/// A dry run needs the permission of the write it previews (C15 §4.6), and a limited
/// caller's preview leaves out what covers every graph.
#[tokio::test]
async fn dry_runs_need_the_write_permission() {
    let s = server();
    let up = |u: &str| format!("PREFIX ex: <http://ex/> {u}");
    let start = head(&s.state, "graphs");
    let dry = |user: &'static str, body: String| {
        let app = s.app.clone();
        async move {
            call(
                &app,
                "POST",
                "/graphs/update?changes=5",
                &[
                    ("authorization", &b(user)),
                    ("content-type", crate::sparql::UPDATE_PREVIEW),
                ],
                &serde_json::json!({ "previewUpdate": body }).to_string(),
            )
            .await
        }
    };
    // a reader may not preview a write
    let r = dry(
        "gra",
        up("INSERT DATA { GRAPH <http://ex/a/1> { ex:n ex:p 1 } }"),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    // nor may a writer preview a write to a graph it cannot write
    let r = dry(
        "grad",
        up("INSERT DATA { GRAPH <http://ex/b/1> { ex:n ex:p 1 } }"),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(
        r.err()["error"],
        "write access to graph <http://ex/b/1> required"
    );
    // a preview of its own graph has the counts of that graph, not the dataset's
    let r = dry(
        "grad",
        up("INSERT DATA { GRAPH <http://ex/a/1> { ex:n ex:p 1 } }"),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert_eq!(j["dryRun"], true);
    assert!(j["commit"].get("quads").is_none(), "{j}");
    assert!(j["commit"].get("inserted").is_none(), "{j}");
    assert_eq!(
        j["graphs"],
        serde_json::json!([{ "graph": "http://ex/a/1", "inserted": 1, "deleted": 0 }])
    );
    assert_eq!(j["changes"]["total"], 1);
    assert!(j["storage"].get("used").is_none(), "{j}");
    // a whole-dataset clear by a limited caller touches the visible graphs only
    let r = dry("grad", up("CLEAR GRAPH <http://ex/a/1>")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["graphs"][0]["deleted"], 2);
    let r = call(
        &s.app,
        "PUT",
        "/graphs/data?graph=http%3A%2F%2Fex%2Fb%2F1&dryRun",
        &[
            ("authorization", &b("grad")),
            ("content-type", "text/turtle"),
        ],
        "<http://ex/n> <http://ex/p> 1 .",
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(head(&s.state, "graphs"), start);
}

/// The service description of `/graphs/sparql` for `user`, as N-Triples.
async fn service_description(app: &Router, user: &str) -> (StatusCode, String) {
    let r = call(
        app,
        "GET",
        "/graphs/sparql",
        &[
            ("authorization", &b(user)),
            ("accept", "application/n-triples"),
        ],
        "",
    )
    .await;
    (r.status, r.text())
}

#[tokio::test]
async fn the_service_description_follows_the_grants() {
    let s = server();
    let name = |g: &str| format!("<http://www.w3.org/ns/sparql-service-description#name> <{g}>");
    let triples = "<http://rdfs.org/ns/void#triples>";
    // every graph, with counts
    let (st, full) = service_description(&s.app, "gfull").await;
    assert_eq!(st, StatusCode::OK, "{full}");
    for g in ["http://ex/a/1", "http://ex/a/2", "http://ex/b/1"] {
        assert!(full.contains(&name(g)), "{full}");
    }
    assert!(full.contains(&format!("{triples} \"3\"")), "{full}");
    // only the readable graphs, and no counts
    let (st, part) = service_description(&s.app, "gra").await;
    assert_eq!(st, StatusCode::OK, "{part}");
    assert!(part.contains(&name("http://ex/a/1")) && part.contains(&name("http://ex/a/2")));
    assert!(
        !part.contains("http://ex/b/1") && !part.contains(triples),
        "{part}"
    );
    // a caller that may not query the dataset gets no description
    let (st, _) = service_description(&s.app, "gep").await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let r = call(
        &s.app,
        "GET",
        "/graphs/sparql",
        &[("accept", "text/turtle")],
        "",
    )
    .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn history_follows_the_graph_grants() {
    let s = server();
    let r = update_as(
        &s.app,
        "graphs",
        &b("gfull"),
        "DELETE DATA { GRAPH <http://ex/b/1> { <http://ex/b1> <http://ex/p> \"secret fox\" } } ; \
         INSERT DATA { GRAPH <http://ex/a/1> { <http://ex/a1> <http://ex/p> \"alpha cat\" } }",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    // SPARQL: the changes of the graphs the caller reads
    let q = "PREFIX hist: <urn:x-sparkles:history#> \
             SELECT ?o { SERVICE hist:changes { << ?s <http://ex/p> ?o >> hist:from 2 } }";
    assert_eq!(
        column(&s.app, "gfull", q).await.unwrap(),
        ["alpha cat", "secret fox"]
    );
    assert_eq!(column(&s.app, "gra", q).await.unwrap(), ["alpha cat"]);
    // HTTP: the same view, and the author the server recorded
    let r = get_as(
        &s.app,
        "/api/v1/datasets/graphs/changes?from=2",
        Some(&b("gfull")),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    let changes = j["changes"].as_array().unwrap();
    assert_eq!(changes.len(), 2);
    assert!(changes.iter().all(|c| c["author"] == "user:gfull"), "{j}");
    let r = get_as(
        &s.app,
        "/api/v1/datasets/graphs/changes?from=2",
        Some(&b("gra")),
    )
    .await;
    let j = r.json();
    let changes = j["changes"].as_array().unwrap();
    assert_eq!(changes.len(), 1, "{j}");
    assert_eq!(changes[0]["graph"], "<http://ex/a/1>");
    // the history endpoint needs the diff grant, which gep's endpoints leave out
    let r = get_as(&s.app, "/api/v1/datasets/graphs/changes", Some(&b("gep"))).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
}

/// A SERVICE call to this server runs in process as its caller, so it sees the
/// caller's graphs and no more (X08-P1-nested-service).
#[tokio::test(flavor = "multi_thread")]
async fn a_service_call_to_this_server_sees_only_the_callers_graphs() {
    let h = |pw: &str| hash_password_with(pw, 8, 1, 1).unwrap();
    let s = build(Fixture {
        extra: format!(
            r#"{}
[[users]]
name = "gfed"
password = "{}"
server = ["federate"]
[[users.grants]]
dataset = "graphs"
level = "read"
graphs = ["http://ex/a/*"]

[[users]]
name = "gfedall"
password = "{}"
server = ["federate"]
datasets = {{ graphs = "read" }}
"#,
            users(),
            h("gfed-pw"),
            h("gfedall-pw"),
        ),
        ..Default::default()
    });
    let ds = s.state.attach("graphs", DbType::Mem, None).unwrap();
    ds.store
        .load(&[Source::from_bytes(
            DATA.as_bytes().to_vec(),
            oxrdfio::RdfFormat::TriG,
            None,
        )])
        .unwrap();
    // nothing listens on the port, so only an in-process call answers
    s.state
        .listener
        .set(crate::self_service::Listener {
            scheme: "http",
            ip: std::net::Ipv4Addr::LOCALHOST.into(),
            port: 9,
        })
        .unwrap();
    let q = "SELECT ?g { SERVICE <http://127.0.0.1:9/graphs/sparql> { GRAPH ?g { } } }";
    assert_eq!(
        column(&s.app, "gfed", q).await.unwrap(),
        ["http://ex/a/1", "http://ex/a/2"]
    );
    assert_eq!(
        column(&s.app, "gfedall", q).await.unwrap(),
        ["http://ex/a/1", "http://ex/a/2", "http://ex/b/1"]
    );
    // a dataset the caller cannot read is refused, and SILENT does not hide it
    let wiki = "SELECT * { SERVICE SILENT <http://127.0.0.1:9/wiki/sparql> { ?s ?p ?o } }";
    let r = call(
        &s.app,
        "GET",
        &format!("/graphs/sparql?query={}", enc(wiki)),
        &[("authorization", &b("gfed")), ("accept", "text/csv")],
        "",
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    // a hidden dataset and a missing one are refused alike
    for name in ["secret", "no-such-dataset"] {
        let q = format!(
            "SELECT * {{ SERVICE SILENT <http://127.0.0.1:9/{name}/sparql> {{ ?s ?p ?o }} }}"
        );
        let r = call(
            &s.app,
            "GET",
            &format!("/graphs/sparql?query={}", enc(&q)),
            &[("authorization", &b("gfed")), ("accept", "text/csv")],
            "",
        )
        .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{name}: {}", r.text());
    }
}

/// A grouped diff (U01 Phase 4) counts the changes of the graphs the caller reads, and
/// reads classes there too: a type triple in a graph the caller cannot read leaves its
/// resource without a class instead of naming it.
#[tokio::test]
async fn grouped_diffs_read_classes_in_the_callers_graphs() {
    let s = server();
    let up = "PREFIX ex: <http://ex/> INSERT DATA { GRAPH <http://ex/b/1> { ex:x a ex:Secret } \
              GRAPH <http://ex/a/1> { ex:x ex:p \"v\" . ex:x ex:q ex:a1 } }";
    assert_eq!(
        update_as(&s.app, "graphs", &b("gfull"), up).await.status,
        StatusCode::OK
    );
    let get = |user: &'static str| {
        let app = s.app.clone();
        async move {
            call(
                &app,
                "GET",
                "/api/v1/datasets/graphs/diff?group=class",
                &[("authorization", &b(user))],
                "",
            )
            .await
        }
    };
    let r = get("gra").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert!(!r.text().contains("Secret"), "{}", r.text());
    let d = r.json();
    assert_eq!(d["added"], 2, "{d}");
    assert!(d.get("logChanges").is_none(), "{d}");
    for g in d["groups"].as_array().unwrap() {
        assert!(g["subjectClass"].is_null(), "{d}");
    }
    let r = get("gfull").await;
    let d = r.json();
    assert_eq!(d["added"], 3, "{d}");
    let secret = d["groups"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|g| g["subjectClass"] == "http://ex/Secret")
        .count();
    assert_eq!(secret, 3, "{d}");
    // a reader of none of the changed graphs gets no groups, and no class
    let r = get("gep").await;
    assert_ne!(r.status, StatusCode::OK, "{}", r.text());
}

/// A template lookup reads only the graphs the caller may read (spec F19 §7.2): a
/// writer of `http://ex/a/1` cannot copy values out of `http://ex/b/1` with `GRAPH`.
#[tokio::test]
async fn template_lookups_follow_the_graph_grants() {
    let s = server();
    let template = "PREFIX ex: <http://ex/>\nCONSTRUCT { ?r ex:copied ?v } WHERE { BIND(IRI(CONCAT(\"http://ex/row/\", ?id)) AS ?r) OPTIONAL { GRAPH ?g { ?x ex:p ?v } } }";
    let body = format!(
        "--X\r\nContent-Disposition: form-data; name=\"template\"\r\n\r\n{template}\r\n--X\r\nContent-Disposition: form-data; name=\"file\"; filename=\"rows.csv\"\r\n\r\nid\n1\n\r\n--X--\r\n"
    );
    let r = call(
        &s.app,
        "POST",
        &format!("/graphs/upload?graph={}&lookup=true", enc("http://ex/a/1")),
        &[
            ("authorization", &b("grad")),
            ("content-type", "multipart/form-data; boundary=X"),
        ],
        &body,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let copied = column(
        &s.app,
        "gfull",
        "SELECT ?v { GRAPH <http://ex/a/1> { <http://ex/row/1> <http://ex/copied> ?v } }",
    )
    .await
    .unwrap();
    assert!(!copied.is_empty(), "the readable graphs were copied");
    assert!(!copied.iter().any(|v| v.contains("secret")), "{copied:?}");
}

/// A view's row count is data: a caller whose grants do not cover the view sees its
/// definition and state without it.
#[tokio::test]
async fn view_metadata_hides_counts_from_narrower_callers() {
    let s = server();
    let body = serde_json::json!({ "query": "SELECT ?s WHERE { GRAPH ?g { ?s ?p ?o } }" });
    let r = call(
        &s.app,
        "PUT",
        "/api/v1/datasets/graphs/views/all",
        &[
            ("authorization", &b("alice")),
            ("content-type", "application/json"),
        ],
        &body.to_string(),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let ds = s.state.get("graphs").unwrap();
    ds.dataset
        .views()
        .wait_built("all", Duration::from_secs(30))
        .unwrap();
    for (user, sees) in [("gfull", true), ("gra", false)] {
        let r = get_as(&s.app, "/api/v1/datasets/graphs/views/all", Some(&b(user))).await;
        assert_eq!(r.status, StatusCode::OK, "{user}: {}", r.text());
        let j = r.json();
        assert_eq!(j.get("rows").is_some(), sees, "{user}: {j}");
        assert_eq!(j.get("stateBytes").is_some(), sees, "{user}: {j}");
        let r = get_as(&s.app, "/api/v1/datasets/graphs/views", Some(&b(user))).await;
        assert_eq!(r.status, StatusCode::OK, "{user}: {}", r.text());
        assert_eq!(r.json()["views"][0].get("rows").is_some(), sees, "{user}");
    }
}

#[cfg(all(feature = "shacl", feature = "shex"))]
#[tokio::test]
async fn restricted_write_hides_combined_guard_results() {
    let s = server();
    let ds = s.state.datasets().get("graphs").cloned().unwrap();
    ds.dataset
        .update("INSERT DATA { GRAPH <http://ex/a/1> { <http://ex/a1> <urn:required> 1 } }")
        .unwrap();
    let cfg = serde_json::json!({
        "format": 4,
        "guards": [
            {"language":"shacl", "mode":"reject", "baseline":"grandfather", "dataGraph":"union",
             "shapes":{"inline":"@prefix sh: <http://www.w3.org/ns/shacl#> . <urn:S> a sh:NodeShape ; sh:targetClass <urn:C> ; sh:property [ sh:path <urn:absent> ; sh:minCount 1 ] ."}},
            {"language":"shex", "mode":"warn", "dataGraph":"union",
             "schema":{"inline":"<urn:HiddenShape> { <http://ex/q> @<urn:Related> } <urn:Related> { <urn:required> . }"},
             "shapeMap":"{FOCUS <http://ex/p> \"secret fox\"}@<urn:HiddenShape>"}
        ]
    });
    let configs = sparkles::write_guard::parse_configs(cfg).unwrap();
    ds.dataset
        .validation()
        .guard()
        .set_guards(configs, &sparkles_shex::NoImports)
        .unwrap();
    let query = "DELETE DATA { GRAPH <http://ex/a/1> { <http://ex/a1> <urn:required> 1 } };
        INSERT DATA { GRAPH <http://ex/a/1> { <urn:n> a <urn:C> } }";
    let head = ds.store.head_commit().seq;
    let request = |user: &'static str, uri: &'static str, ct: &'static str, body: String| {
        let app = s.app.clone();
        async move {
            call(
                &app,
                "POST",
                uri,
                &[
                    ("authorization", &b(user)),
                    ("content-type", ct),
                    ("accept", "text/turtle"),
                ],
                &body,
            )
            .await
        }
    };
    let update = "application/sparql-update";
    let restricted = request("grad", "/graphs/update", update, query.to_owned()).await;
    assert_eq!(
        restricted.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        restricted.text()
    );
    assert!(restricted.json()["validation"].is_null());
    assert!(!restricted.text().contains("HiddenShape"));
    assert!(!restricted.text().contains("http://ex/b1"));

    assert!(restricted.header("sparkles-dry-run").is_empty());
    let envelope = serde_json::json!({ "previewUpdate": query }).to_string();
    for (uri, ct, body) in [
        ("/graphs/update?dryRun=true", update, query.to_owned()),
        ("/graphs/update", crate::sparql::UPDATE_PREVIEW, envelope),
    ] {
        let preview = request("grad", uri, ct, body).await;
        assert_eq!(
            preview.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            preview.text()
        );
        assert_eq!(preview.header("content-type"), "application/json");
        assert_eq!(preview.header("sparkles-dry-run"), "true");
        assert_eq!(preview.header("sparkles-dry-run-outcome"), "rejected");
        assert!(preview.header("sparkles-validation").is_empty());
        let report = preview.json();
        assert_eq!(report["outcome"], "rejected");
        assert_eq!(report["head"], head);
        assert!(report["commit"].is_object(), "{report}");
        assert!(report["error"].is_string(), "{report}");
        assert!(report.get("validation").is_none(), "{report}");
        assert!(!preview.text().contains("HiddenShape"));
        assert!(!preview.text().contains("http://ex/b1"));
    }

    let unrestricted = request("gfull", "/graphs/update", update, query.to_owned()).await;
    assert_eq!(unrestricted.status, StatusCode::UNPROCESSABLE_ENTITY);
    let report = unrestricted.json();
    assert_eq!(
        report["validation"]["guards"][1]["results"][0]["node"]["value"], "http://ex/b1",
        "{report}"
    );
    assert_eq!(ds.store.head_commit().seq, head);
}

#[tokio::test]
async fn change_feed_streams_share_pages_only_within_a_view() {
    use crate::changes::share_tests::reads;
    use futures_util::StreamExt;
    let s = server();
    let ds = s.state.get("graphs").unwrap();
    let up = "INSERT DATA { GRAPH <http://ex/b/1> { <http://ex/x> <http://ex/p> 1 } \
              GRAPH <http://ex/a/2> { <http://ex/x> <http://ex/p> 2 } }";
    assert_eq!(
        update_as(&s.app, "graphs", &b("gfull"), up).await.status,
        StatusCode::OK
    );
    let before = reads(&ds, 1);
    // two streams of each caller, opened together
    let users = ["gra", "gfull", "grad", "gra", "gfull", "grad"];
    let mut tasks = Vec::new();
    for user in users {
        let app = s.app.clone();
        tasks.push(tokio::spawn(async move {
            let req = Request::get("/api/v1/datasets/graphs/change-feed?after=1")
                .header("accept", "text/event-stream")
                .header("authorization", b(user))
                .extension(ConnectInfo(default_peer()))
                .body(Body::empty())
                .unwrap();
            let res = app.oneshot(req).await.unwrap();
            assert_eq!(res.status(), StatusCode::OK, "{user}");
            let mut body = res.into_body().into_data_stream();
            let mut buf = Vec::new();
            loop {
                if let Some(end) = buf.windows(2).position(|w| w == b"\n\n") {
                    let ev: Vec<u8> = buf.drain(..end + 2).collect();
                    if ev.starts_with(b"event: ") {
                        return String::from_utf8(ev).unwrap();
                    }
                    continue;
                }
                let chunk = tokio::time::timeout(Duration::from_secs(10), body.next())
                    .await
                    .expect("an event within 10 s")
                    .expect("the stream is open")
                    .unwrap();
                buf.extend_from_slice(&chunk);
            }
        }));
    }
    let mut events = Vec::new();
    for t in tasks {
        events.push(t.await.unwrap());
    }
    // The two unrestricted streams share one read. A restricted view carries the
    // server's disclosure guard, whose decider is equal only to itself, so no two
    // restricted requests are proven to have the same view: each reads its own page,
    // outside the shared pages.
    assert_eq!(reads(&ds, 1) - before, 1 + 2 + 2);
    for (i, ev) in events.iter().enumerate() {
        assert!(ev.starts_with("event: commit\nid: 2\ndata: "), "{ev}");
        assert_eq!(ev, &events[i % 3], "{}", users[i]);
    }
    let (gra, gfull, grad) = (&events[0], &events[1], &events[2]);
    assert!(gra.contains("ex/a/2") && !gra.contains("ex/b/1"), "{gra}");
    assert!(
        gfull.contains("ex/a/2") && gfull.contains("ex/b/1"),
        "{gfull}"
    );
    assert!(
        grad.contains("ex/a/2") && !grad.contains("ex/b/1"),
        "{grad}"
    );
    // a narrower caller's commit has no quad counts
    let data = |ev: &str| -> serde_json::Value {
        serde_json::from_str(ev.lines().nth(2).unwrap().strip_prefix("data: ").unwrap()).unwrap()
    };
    assert!(data(gra)["commit"].get("quads").is_none(), "{gra}");
    assert!(data(gfull)["commit"]["quads"].is_u64(), "{gfull}");
}

#[cfg(feature = "reasoning")]
#[tokio::test]
async fn rdfs_graph_reads_never_derive_from_a_hidden_data_graph() {
    use sparkles::reasoning::rdfs::NewSchema;
    let s = build_with_dataset(
        users(),
        "graphs",
        DbType::Persistent,
        r#"
        <urn:owns> <http://www.w3.org/2000/01/rdf-schema#range> <urn:Pet> .
        <http://ex/a/1> { <urn:alex> <urn:owns> <urn:visible> . }
        <http://ex/b/1> { <urn:alex> <urn:owns> <urn:secret> . }
    "#,
        oxrdfio::RdfFormat::TriG,
    );
    s.state
        .get("graphs")
        .unwrap()
        .dataset
        .reasoning()
        .rdfs()
        .set(NewSchema::Graph("default".into()))
        .unwrap();
    let q = "SELECT ?g { GRAPH ?g { ?x a+ <urn:Pet> } }";
    assert_eq!(column(&s.app, "gra", q).await.unwrap(), ["http://ex/a/1"]);
    let graph = "/graphs/get?graph=http%3A%2F%2Fex%2Fa%2F1";
    let describe = "/graphs/sparql?query=DESCRIBE%20%3Curn%3Avisible%3E%20%3Curn%3Asecret%3E";
    // SPARQL uses the dataset schema. A graph export also requires
    // permission to read that schema, here held only by grad.
    for (path, accept, user, inferred) in [
        ("/graphs/data", "application/n-quads", "gra", false),
        (graph, "application/n-triples", "gra", false),
        (graph, "application/n-triples", "grad", true),
        (describe, "application/n-triples", "gra", true),
    ] {
        let r = call(
            &s.app,
            "GET",
            path,
            &[("authorization", &b(user)), ("accept", accept)],
            "",
        )
        .await;
        assert_eq!(r.status, StatusCode::OK, "{path}: {}", r.text());
        assert!(r.text().contains("<urn:visible>"), "{path}: {}", r.text());
        assert_eq!(
            r.text().contains("<urn:Pet>"),
            inferred,
            "{user} {path}: {}",
            r.text()
        );
        assert!(!r.text().contains("secret"), "{path}: {}", r.text());
        assert!(!r.text().contains("range>"), "{path}: {}", r.text());
    }
}

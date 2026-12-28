//! The graph overview's groups route (U06) under restricted views: a caller limited to
//! one named graph, callers under protections of a class and a predicate, all or some of
//! them lifted, and a caller
//! whose grant covers only the info endpoint. An answer never holds a class, a count or a
//! member the caller's SPARQL queries could not read, and the cache never serves one
//! caller's answer to another.

use super::*;
use serde_json::json;

/// The dataset `ov`, read as the union of its named graphs: half of the people in each.
const DATA: &str = r#"@prefix ex: <http://ex/> .
<http://ex/ga> {
  ex:p1 a ex:Person ; ex:city "Oslo" ; ex:knows ex:p3 .
  ex:p2 a ex:Person ; ex:city "Oslo" ; ex:knows ex:s1 .
}
<http://ex/gb> {
  ex:p3 a ex:Person ; ex:city "Kyoto" ; ex:salary 10 .
  ex:p4 a ex:Person ; ex:city "Kyoto" ; ex:salary 20 .
  ex:s1 a ex:Secret ; ex:city "Oslo" .
}
"#;

fn users() -> String {
    format!(
        r#"
[[protections]]
name = "secrets"
dataset = "ov"
classes = ["http://ex/Secret"]

[[protections]]
name = "salaries"
dataset = "ov"
predicates = ["http://ex/salary"]

[roles.reader]
[[roles.reader.grants]]
dataset = "ov"
level = "read"
lifts = ["secrets", "salaries"]

[[users]]
name = "ofull"
password = "{ofull}"
roles = ["reader"]

[[users]]
name = "oga"
password = "{oga}"
roles = []
[[users.grants]]
dataset = "ov"
level = "read"
graphs = ["http://ex/ga"]
lifts = ["secrets", "salaries"]

[[users]]
name = "oprot"
password = "{oprot}"
datasets = {{ ov = "read" }}

[[users]]
name = "olift"
password = "{olift}"
roles = []
[[users.grants]]
dataset = "ov"
level = "read"
lifts = ["secrets"]

[[users]]
name = "oinfo"
password = "{oinfo}"
[[users.grants]]
dataset = "ov"
level = "read"
endpoints = ["info"]
"#,
        ofull = user_pw("ofull"),
        oga = user_pw("oga"),
        oprot = user_pw("oprot"),
        olift = user_pw("olift"),
        oinfo = user_pw("oinfo"),
    )
}

fn server() -> (tempfile::TempDir, Router) {
    let opts = StoreOptions {
        union_default_graph: true,
        ..Default::default()
    };
    let (dir, _st, app) = build_custom_auth(users(), opts, "ov", DATA, oxrdfio::RdfFormat::TriG);
    (dir, app)
}

async fn groups(app: &Router, user: &str, body: J) -> R {
    post_json_user(
        app,
        user,
        "/api/v1/datasets/ov/graph/groups",
        &body.to_string(),
    )
    .await
}

fn sizes(a: &J) -> Vec<(String, u64)> {
    let mut v: Vec<_> = a["groups"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| {
            (
                g["label"].as_str().unwrap().to_string(),
                g["size"].as_u64().unwrap(),
            )
        })
        .collect();
    v.sort();
    v
}

#[tokio::test]
async fn the_overview_shows_only_what_the_caller_reads() {
    let (_dir, app) = server();
    let by_city = json!({ "within": { "class": "http://ex/Person" }, "by": { "property": "http://ex/city" } });
    let members = json!({ "within": { "class": "http://ex/Person" }, "by": "members" });

    // a reader of everything: four people in two cities
    let r = groups(&app, "ofull", by_city.clone()).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(
        sizes(&r.json()),
        vec![("Kyoto".into(), 2), ("Oslo".into(), 2)]
    );
    let r = groups(&app, "ofull", members.clone()).await;
    assert_eq!(r.json()["members"].as_array().unwrap().len(), 4);
    assert!(r.text().contains("c:http://ex/Secret"), "{}", r.text());

    // limited to the graph of half of the people (A7): the same requests, right after
    // the wider caller's, count the visible half only
    let r = groups(&app, "oga", by_city.clone()).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let a = r.json();
    assert_eq!(a["within"]["size"], 2, "{a}");
    assert_eq!(sizes(&a), vec![("Oslo".into(), 2)]);
    assert!(!r.text().contains("Kyoto"), "{}", r.text());
    let r = groups(&app, "oga", members.clone()).await;
    let a = r.json();
    let iris: Vec<&str> = a["members"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["iri"].as_str().unwrap())
        .collect();
    assert_eq!(iris, ["http://ex/p1", "http://ex/p2"]);
    // p1 knows p3, whose type is in the other graph: no edge reveals it
    assert!(
        !r.text().contains("p3") && !r.text().contains("p4"),
        "{}",
        r.text()
    );

    // under the protections: no Secret class, member, count or link, and no salary
    let r = groups(&app, "oprot", members.clone()).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["members"].as_array().unwrap().len(), 4);
    assert!(
        !r.text().contains("Secret") && !r.text().contains("s1"),
        "{}",
        r.text()
    );
    let r = groups(
        &app,
        "oprot",
        json!({ "within": { "class": "http://ex/Secret" } }),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["within"]["size"], 0, "{}", r.text());
    assert!(r.json()["members"].as_array().unwrap().is_empty());
    let r = groups(
        &app,
        "oprot",
        json!({ "within": { "class": "http://ex/Person" }, "by": { "property": "http://ex/salary" } }),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    // a reader with the protections lifted sees the salaries
    let r = groups(
        &app,
        "ofull",
        json!({ "within": { "class": "http://ex/Person" }, "by": { "property": "http://ex/salary" } }),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());

    // a grant of the info endpoint alone reads the class profiles, not the groups
    let r = groups(&app, "oinfo", by_city).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    let r = call(
        &app,
        "GET",
        "/api/v1/datasets/ov/schema/profiles",
        &[("authorization", &b("oinfo"))],
        "",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
}

/// Callers with the same graphs but different lifted protections read different data, and
/// the cache keeps their answers apart, for the groups and for the class profiles.
#[tokio::test]
async fn partly_lifted_protections_do_not_share_cached_answers() {
    let (_dir, app) = server();
    let members = json!({ "within": { "class": "http://ex/Person" }, "by": "members" });
    // olift lifts the Secret protection only, and warms the cache first
    let r = groups(&app, "olift", members.clone()).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert!(r.text().contains("c:http://ex/Secret"), "{}", r.text());
    let r = groups(&app, "oprot", members).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert!(!r.text().contains("Secret"), "{}", r.text());

    let profiles = |user: &'static str| {
        let app = app.clone();
        async move {
            call(
                &app,
                "GET",
                "/api/v1/datasets/ov/schema/profiles",
                &[("authorization", &b(user))],
                "",
            )
            .await
        }
    };
    let r = profiles("olift").await;
    assert!(r.text().contains("http://ex/Secret"), "{}", r.text());
    let r = profiles("oprot").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert!(!r.text().contains("http://ex/Secret"), "{}", r.text());
}

/// The dataset a request names with `default-graph-uri` is part of the cached answer's key.
#[tokio::test]
async fn the_selected_default_graph_is_part_of_the_cache_key() {
    let (_dir, app) = server();
    let body = json!({ "within": { "class": "http://ex/Person" }, "by": "members" }).to_string();
    let mut seen = Vec::new();
    for g in ["http://ex/ga", "http://ex/gb"] {
        let r = call(
            &app,
            "POST",
            &format!(
                "/api/v1/datasets/ov/graph/groups?default-graph-uri={}",
                percent_encoding::utf8_percent_encode(g, percent_encoding::NON_ALPHANUMERIC)
            ),
            &[
                ("authorization", &b("ofull")),
                ("content-type", "application/json"),
            ],
            &body,
        )
        .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        let iris: Vec<String> = r.json()["members"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["iri"].as_str().unwrap().to_string())
            .collect();
        seen.push(iris);
    }
    assert_eq!(seen[0], ["http://ex/p1", "http://ex/p2"]);
    assert_eq!(seen[1], ["http://ex/p3", "http://ex/p4"]);
}

async fn facets(app: &Router, user: &str, body: J) -> R {
    call(
        app,
        "POST",
        "/api/v1/datasets/ov/graph/facets",
        &[
            ("authorization", &b(user)),
            ("content-type", "application/json"),
        ],
        &body.to_string(),
    )
    .await
}

/// The facets route (U11 A8) counts only what the caller reads: a caller limited to one
/// graph counts its half of the people, protected salaries count as missing, and an
/// answer cached for a wider caller is never served to a narrower one.
#[tokio::test]
async fn facets_count_only_what_the_caller_reads() {
    let (_dir, app) = server();
    let body = json!({
        "within": { "class": "http://ex/Person" },
        "facets": [{ "property": "http://ex/city" }, { "property": "http://ex/salary" }],
        "candidates": true,
    });
    let city = |a: &J| -> Vec<(String, u64)> {
        let mut v: Vec<_> = a["facets"][0]["values"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| {
                (
                    v["value"]["value"].as_str().unwrap().to_string(),
                    v["count"].as_u64().unwrap(),
                )
            })
            .collect();
        v.sort();
        v
    };
    let r = facets(&app, "ofull", body.clone()).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let a = r.json();
    assert_eq!(a["size"], 4, "{a}");
    assert_eq!(city(&a), vec![("Kyoto".into(), 2), ("Oslo".into(), 2)]);
    assert_eq!(a["facets"][1]["missing"], 2, "{a}");

    let r = facets(&app, "oga", body.clone()).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let a = r.json();
    assert_eq!(a["size"], 2, "{a}");
    assert_eq!(city(&a), vec![("Oslo".into(), 2)]);
    assert!(!r.text().contains("Kyoto"), "{}", r.text());
    assert_eq!(a["facets"][1]["missing"], 2, "{a}");

    // a protected predicate's values count as missing, and it is no candidate
    let r = facets(&app, "olift", body.clone()).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let a = r.json();
    assert_eq!(a["size"], 4, "{a}");
    assert_eq!(a["facets"][1]["missing"], 4, "{a}");
    assert!(
        !a["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["property"] == "http://ex/salary"),
        "{a}"
    );
    // a brush on the hidden predicate keeps nobody
    let r = facets(
        &app,
        "olift",
        json!({
            "within": { "class": "http://ex/Person" },
            "facets": [{ "property": "http://ex/city" }],
            "filters": [{ "property": "http://ex/salary", "range": [0, 100] }],
        }),
    )
    .await;
    assert_eq!(r.json()["matching"], 0, "{}", r.text());

    // a grant of the info endpoint only cannot count
    let r = facets(&app, "oinfo", body).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
}

/// People with vectors in both graphs, a protected entity beside them and a second city
/// for p1 in the graph that `oga` does not read.
const HIDDEN: &str = r#"@prefix ex: <http://ex/> .
<http://ex/gb> {
  ex:p1 ex:city "Kyoto" .
  ex:p4 a ex:Person ; ex:city "Kyoto" ; ex:emb "[90, -70, 40]"^^<urn:x-sparkles:vector> .
  ex:p5 a ex:Robot ; ex:city "Kyoto" ; ex:emb "[-60, 80, 10]"^^<urn:x-sparkles:vector> .
}
"#;
const SECRET: &str = r#"@prefix ex: <http://ex/> .
<http://ex/ga> { ex:s1 a ex:Secret ; ex:emb "[5, 50, -90]"^^<urn:x-sparkles:vector> . }
"#;
const READABLE: &str = r#"@prefix ex: <http://ex/> .
<http://ex/ga> {
  ex:p1 a ex:Person ; ex:city "Oslo" ; ex:emb "[1, 0, 0]"^^<urn:x-sparkles:vector> .
  ex:p2 a ex:Person ; ex:city "Oslo" ; ex:emb "[0, 2, 0]"^^<urn:x-sparkles:vector> .
  ex:p3 a ex:Person ; ex:city "Oslo" ; ex:emb "[0, 1, 4]"^^<urn:x-sparkles:vector> .
}
"#;

/// A server whose dataset `ov` holds `parts`, with the vector index `v` over them. The
/// parts after `packed` are loaded once the index is built, so their vectors are in the
/// delta.
fn vectors(parts: &[&str], packed: usize) -> (tempfile::TempDir, Arc<AppState>, Router) {
    let opts = StoreOptions {
        union_default_graph: true,
        ..Default::default()
    };
    let trig = oxrdfio::RdfFormat::TriG;
    let (dir, st, app) = build_custom_auth(users(), opts, "ov", parts[0], trig);
    let ds = st.get("ov").unwrap();
    let store = &ds.store;
    for part in &parts[1..packed] {
        auth_test_support::load_rdf(store, part, trig);
    }
    store.compact().unwrap();
    let mut cfg = sparkles::vector::VectorIndexConfig::new("http://ex/emb", 3);
    cfg.metric = sparkles::vector::Metric::Euclidean;
    store.create_vector_index("v", cfg).unwrap();
    assert_eq!(store.wait_vector_index("v").unwrap().state, "ready");
    for part in &parts[packed..] {
        auth_test_support::load_rdf(store, part, trig);
    }
    (dir, st, app)
}

async fn projection(app: &Router, user: &str, method: &str, query: &str) -> R {
    let uri = format!("/api/v1/datasets/ov/indexes/vector/v/projection{query}");
    call(app, method, &uri, &[("authorization", &b(user))], "").await
}

/// The entities of an answer with their positions, by name.
fn placed(a: &J) -> Vec<(String, f64, f64)> {
    let mut v: Vec<_> = a["points"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            (
                p["entity"].as_str().unwrap().to_string(),
                p["x"].as_f64().unwrap(),
                p["y"].as_f64().unwrap(),
            )
        })
        .collect();
    v.sort_by(|a, b| a.0.cmp(&b.0));
    v
}

/// A restricted caller's projection (U11 A8) equals the one of a dataset that holds only
/// what the caller reads: the same entities, positions, counts, classes and colours,
/// whether the hidden vectors are in the index file or in the delta.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_projection_depends_only_on_what_the_caller_reads() {
    let (_only_dir, _only_st, only) = vectors(&[READABLE], 1);
    let sum = projection(&only, "oga", "POST", "").await;
    assert_eq!(sum.status, StatusCode::OK, "{}", sum.text());
    let colour = "?colour=http://ex/city";
    let want = projection(&only, "oga", "GET", colour).await.json();
    assert_eq!(placed(&want).len(), 3, "{want}");

    // the readable quads first, so that the hidden ones are either packed or inserted
    for packed in [3, 1] {
        let (_dir, _st, app) = vectors(&[READABLE, HIDDEN, SECRET], packed);
        let r = projection(&app, "oga", "POST", "").await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        assert_eq!(r.json()["vectors"], 4, "oga lifts the protection of s1");

        // oprot reads both graphs and not the protected entity
        let r = projection(&app, "oprot", "POST", "").await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        assert_eq!(r.json()["vectors"], 5, "{}", r.text());
        let got = projection(&app, "oprot", "GET", "").await;
        assert!(!got.text().contains("s1"), "{}", got.text());
        assert!(!got.text().contains("Secret"), "{}", got.text());

        // each caller reads its own projection
        let got = projection(&app, "oga", "GET", colour).await.json();
        assert_eq!(placed(&got).len(), 4, "{got}");
    }

    for packed in [2, 1] {
        let (_dir, _st, app) = vectors(&[READABLE, HIDDEN], packed);
        let r = projection(&app, "oga", "POST", "").await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        assert_eq!(r.json()["bytes"], sum.json()["bytes"]);
        let r = projection(&app, "oga", "GET", colour).await;
        assert!(
            !r.text().contains("Kyoto") && !r.text().contains("Robot"),
            "{}",
            r.text()
        );
        let got = r.json();
        for key in ["vectors", "entities", "dimension", "classes", "colour"] {
            assert_eq!(got[key], want[key], "{key}: {got}");
        }
        for (g, w) in placed(&got).iter().zip(placed(&want).iter()) {
            assert_eq!(g.0, w.0);
            assert!(
                (g.1 - w.1).abs() < 1e-4 && (g.2 - w.2).abs() < 1e-4,
                "{g:?} is not at {w:?}"
            );
        }
    }
}

/// What a restricted caller is refused: the neighbour layout, whose links span hidden
/// vectors, the status route, and an index it reads no vector of, which is refused as a
/// missing one is. A grant without the query endpoint gets nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn restricted_projections_refuse_without_telling_what_is_hidden() {
    let (_dir, _st, app) = vectors(&[HIDDEN], 1);
    let hidden = projection(&app, "oga", "POST", "").await;
    assert_eq!(hidden.status, StatusCode::NOT_FOUND, "{}", hidden.text());
    let missing = call(
        &app,
        "POST",
        "/api/v1/datasets/ov/indexes/vector/nope/projection",
        &[("authorization", &b("oga"))],
        "",
    )
    .await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    assert_eq!(
        hidden.err()["error"].as_str().unwrap(),
        missing.err()["error"]
            .as_str()
            .unwrap()
            .replace("nope", "v")
    );
    for user in ["oga", "olift", "ofull"] {
        let r = projection(&app, user, "POST", "?method=neighbours").await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{user}: {}", r.text());
        let r = call(
            &app,
            "GET",
            "/api/v1/datasets/ov/indexes/vector",
            &[("authorization", &b(user))],
            "",
        )
        .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{user}: {}", r.text());
    }
    for method in ["POST", "GET"] {
        let r = projection(&app, "oinfo", method, "").await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    }
}

/// The query memory pool pays for a restricted projection. One it cannot hold is refused
/// without a size, whether the view or the computation is too large, and gives everything
/// back, and a kept one holds about its own bytes until a commit drops it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_memory_pool_pays_for_restricted_projections() {
    use std::fmt::Write as _;
    let build = |vectors: usize, pool: u64| {
        // left in the delta, since a compaction needs more than a small pool
        let mut data = String::from("<http://ex/ga> {\n");
        for i in 0..vectors {
            writeln!(
                data,
                "<http://ex/v{i}> <http://ex/emb> \"[{i}, {}, 1]\"^^<urn:x-sparkles:vector> .",
                i % 7
            )
            .unwrap();
        }
        data.push('}');
        let (dir, st, app) = auth_test_support::build_custom_auth_with(
            users(),
            StoreOptions::default(),
            "ov",
            &data,
            oxrdfio::RdfFormat::TriG,
            |dir, opts| {
                AppState::with_memory(dir, opts, std::time::Duration::from_secs(30), Some(pool))
                    .unwrap()
            },
            router,
        );
        let store = &st.get("ov").unwrap().store;
        let mut cfg = sparkles::vector::VectorIndexConfig::new("http://ex/emb", 3);
        cfg.metric = sparkles::vector::Metric::Euclidean;
        store.create_vector_index("v", cfg).unwrap();
        assert_eq!(store.wait_vector_index("v").unwrap().state, "ready");
        (dir, st, app)
    };

    // 12,000 vectors need more than 1 MiB to compute
    let (_dir, st, app) = build(12_000, 1 << 20);
    let pool = st.catalog.pool().unwrap().clone();
    for user in ["oga", "oprot"] {
        let r = projection(&app, user, "POST", "").await;
        assert_eq!(r.status, StatusCode::INSUFFICIENT_STORAGE, "{}", r.text());
        assert_eq!(
            r.err()["error"],
            "the server has no memory for this projection now; try again when fewer queries run"
        );
        assert_eq!(pool.granted(), 0);
    }

    // an admission takes the whole of this pool, so a kept projection would lock every
    // later request out: it is refused, and the next query runs
    let (_dir, st, app) = build(200, 8 << 20);
    let pool = st.catalog.pool().unwrap().clone();
    let r = projection(&app, "oga", "POST", "").await;
    assert_eq!(r.status, StatusCode::INSUFFICIENT_STORAGE, "{}", r.text());
    assert_eq!(pool.granted(), 0);
    let ask = "/ov/sparql?query=ASK%7B%7D";
    let r = call(&app, "GET", ask, &[("authorization", &b("oga"))], "").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());

    // this pool has one granule beside an admission, which keeps the projection while
    // queries, reads of the projection and its replacement are admitted
    let (_dir, st, app) = build(200, 20 << 20);
    let pool = st.catalog.pool().unwrap().clone();
    for _ in 0..2 {
        let r = projection(&app, "oga", "POST", "").await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        assert!(pool.granted() >= r.json()["bytes"].as_u64().unwrap());
        assert!(
            pool.granted() <= sparkles::sparql::pool::GRANULE,
            "{}",
            pool.granted()
        );
        let r = call(&app, "GET", ask, &[("authorization", &b("oga"))], "").await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        let r = projection(&app, "oga", "GET", "").await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    }
    auth_test_support::load_rdf(
        &st.get("ov").unwrap().store,
        "<http://ex/ga> { <http://ex/v1> a <http://ex/Thing> . }",
        oxrdfio::RdfFormat::TriG,
    );
    let r = projection(&app, "oga", "GET", "").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
    assert_eq!(pool.granted(), 0);
}

/// A restricted caller's projection is answered only at the commit it read, since a later
/// commit may put an entity under a protection.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_commit_drops_a_restricted_projection() {
    let (_dir, st, app) = vectors(&[READABLE], 1);
    let r = projection(&app, "oprot", "POST", "").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = projection(&app, "oprot", "GET", "").await;
    assert!(r.text().contains("http://ex/p3"), "{}", r.text());
    auth_test_support::load_rdf(
        &st.get("ov").unwrap().store,
        "<http://ex/ga> { <http://ex/p3> a <http://ex/Secret> . }",
        oxrdfio::RdfFormat::TriG,
    );
    let r = projection(&app, "oprot", "GET", "").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
    let r = projection(&app, "oprot", "POST", "").await;
    assert_eq!(r.json()["entities"], 2, "{}", r.text());
    let r = projection(&app, "oprot", "GET", "").await;
    assert!(!r.text().contains("http://ex/p3"), "{}", r.text());
}

/// Vectors of a protected predicate, in the graph that `oga` does not read.
const PAY: &str = r#"@prefix ex: <http://ex/> .
<http://ex/gb> {
  ex:p5 ex:salary "[3, 1, 2]"^^<urn:x-sparkles:vector> .
  ex:p4 ex:salary "[1, 2, 3]"^^<urn:x-sparkles:vector> .
}
"#;

/// The names of the indexes a caller is told it can project, after the checks every
/// restricted listing passes.
async fn projectable(app: &Router, user: &str) -> Vec<String> {
    let uri = "/api/v1/datasets/ov/indexes/vector-projections";
    let r = call(app, "GET", uri, &[("authorization", &b(user))], "").await;
    assert_eq!(r.status, StatusCode::OK, "{user}: {}", r.text());
    let a = r.json();
    assert_eq!(a["limited"], true, "{user}: {a}");
    let mut names = Vec::new();
    for i in a["indexes"].as_array().unwrap() {
        assert_eq!(i["methods"], json!(["pca"]), "{user}: {a}");
        assert_eq!(i["dimension"], 3, "{user}: {a}");
        // no count tells of the hidden vectors
        let mut members: Vec<&str> = i.as_object().unwrap().keys().map(String::as_str).collect();
        members.sort_unstable();
        assert_eq!(
            members,
            ["dimension", "methods", "metric", "name", "predicate"]
        );
        names.push(i["name"].as_str().unwrap().to_string());
    }
    names
}

/// What a caller reads of the index's predicate need not be a vector of the index: an
/// ordinary literal and a vector of another dimension name it to no caller, whether the
/// index file or the delta would hold them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_listing_ignores_readable_values_that_are_no_vectors_of_the_index() {
    const LITERAL: &str = r#"@prefix ex: <http://ex/> .
<http://ex/ga> { ex:p1 a ex:Person ; ex:emb "[1, 0, 0]" . }
"#;
    const OTHER_DIMENSION: &str = r#"@prefix ex: <http://ex/> .
<http://ex/ga> { ex:p2 a ex:Person ; ex:emb "[1, 0]"^^<urn:x-sparkles:vector> . }
"#;
    for part in [LITERAL, OTHER_DIMENSION] {
        for packed in [2, 1] {
            let (_dir, st, app) = vectors(&[HIDDEN, part], packed);
            assert!(projectable(&app, "oga").await.is_empty(), "{part}");
            for method in ["POST", "GET"] {
                let r = projection(&app, "oga", method, "").await;
                assert_eq!(r.status, StatusCode::NOT_FOUND, "{part}: {}", r.text());
            }
            // one vector of the index's dimension beside them is enough
            let store = &st.get("ov").unwrap().store;
            auth_test_support::load_rdf(store, READABLE, oxrdfio::RdfFormat::TriG);
            assert_eq!(projectable(&app, "oga").await, ["v"]);
            let r = projection(&app, "oga", "POST", "").await;
            assert_eq!(r.status, StatusCode::OK, "{part}: {}", r.text());
            assert_eq!(r.json()["entities"], 3, "{part}");
        }
    }
}

/// The listing names an index to a restricted caller exactly when the caller can project
/// it: when it reads one of its vectors, in the index file or in the delta.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_listing_names_only_the_indexes_the_caller_reads() {
    let pay = |st: &Arc<AppState>| {
        let store = &st.get("ov").unwrap().store;
        let cfg = sparkles::vector::VectorIndexConfig::new("http://ex/salary", 3);
        store.create_vector_index("pay", cfg).unwrap();
        assert_eq!(store.wait_vector_index("pay").unwrap().state, "ready");
    };
    for packed in [4, 1] {
        let (_dir, st, app) = vectors(&[READABLE, HIDDEN, SECRET, PAY], packed);
        pay(&st);
        for (user, names) in [
            ("oga", vec!["v"]),
            ("oprot", vec!["v"]),
            ("olift", vec!["v"]),
            ("ofull", vec!["pay", "v"]),
        ] {
            assert_eq!(projectable(&app, user).await, names, "{user}");
            for name in ["v", "pay"] {
                let uri = format!("/api/v1/datasets/ov/indexes/vector/{name}/projection");
                let r = call(&app, "POST", &uri, &[("authorization", &b(user))], "").await;
                assert_eq!(
                    r.status != StatusCode::NOT_FOUND,
                    names.contains(&name),
                    "{user} {name}: {}",
                    r.text()
                );
            }
        }
        // a grant of the info endpoint alone reads no vector
        let uri = "/api/v1/datasets/ov/indexes/vector-projections";
        let r = call(&app, "GET", uri, &[("authorization", &b("oinfo"))], "").await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    }

    // an index whose vectors are all hidden is not named until a readable one arrives
    let (_dir, st, app) = vectors(&[HIDDEN], 1);
    assert!(projectable(&app, "oga").await.is_empty());
    let store = &st.get("ov").unwrap().store;
    auth_test_support::load_rdf(store, READABLE, oxrdfio::RdfFormat::TriG);
    assert_eq!(projectable(&app, "oga").await, ["v"]);
}

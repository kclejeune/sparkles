//! Watches on entities: the routes, the follower's matching of entity and subtree
//! watches, the access checks and the file.

#[allow(unused_imports)]
mod parent_imports {
    pub use chrono::{DateTime, Utc};
    pub use parking_lot::{Condvar, Mutex};
    pub use serde::{Deserialize, Serialize};
    #[cfg(feature = "auth")]
    pub use sparkles_runtime::auth::EmailClaim;
    pub use sparkles_runtime::auth::{Identity, Kind, Principal};
    pub use sparkles_runtime::state::AppState;
    pub use std::collections::BTreeMap;
    pub use std::path::PathBuf;
    pub use std::sync::Arc;
    pub use std::sync::atomic::{AtomicU64, Ordering};
    pub use std::time::{Duration, Instant};
}
#[allow(unused_imports)]
use parent_imports::*;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode};
use serde_json::{Value as J, json};
use sparkles_runtime::auth::Peer;
use sparkles_runtime::state::DbType;
use sparkles_runtime::watches::follow::Followers;
use sparkles_runtime::watches::*;
use tower::ServiceExt;

const RDFS: &str = "http://www.w3.org/2000/01/rdf-schema#";
const G: &str = "urn:g:onto";

struct Srv {
    _dir: tempfile::TempDir,
    st: Arc<AppState>,
    app: Router,
    f: Followers,
}

fn auth_config() -> String {
    let h = |pw: &str| sparkles_runtime::auth::hash_password_with(pw, 8, 1, 1).unwrap();
    format!(
        r#"
version = 1

[[users]]
name = "alice"
password = "{}"
server = ["server-admin"]

[[users]]
name = "bob"
password = "{}"
email = "bob@example.org"

[[users.grants]]
dataset = "ds"
level = "write"

[[users]]
name = "erin"
password = "{}"

[[users.grants]]
dataset = "ds"
level = "read"
graphs = ["urn:g:open"]

[[users]]
name = "rita"
password = "{}"

[[users.grants]]
dataset = "ds"
level = "read"
branches = ["dev"]

[[users]]
name = "pat"
password = "{}"
datasets = {{ pds = "read", cds = "read" }}

# reads every graph and writes one
[[users]]
name = "wendy"
password = "{}"

[[users.grants]]
dataset = "ds"
level = "read"

[[users.grants]]
dataset = "ds"
level = "write"
graphs = ["urn:g:onto"]

[roles.readers]
datasets = {{ ds = "read" }}

[external]
allowed_groups = ["staff"]
group_roles = {{ staff = ["readers"] }}

[proxy]
trusted = ["127.0.0.3/32"]
user_header = "X-User"
groups_header = "X-Groups"
verified_email_header = "X-Email"

[[protections]]
name = "hidden"
dataset = "pds"
predicates = ["urn:secret", "http://www.w3.org/2004/02/skos/core#narrower"]

[[protections]]
name = "classed"
dataset = "cds"
classes = ["urn:Secret"]
"#,
        h("alice-pw"),
        h("bob-pw"),
        h("erin-pw"),
        h("rita-pw"),
        h("pat-pw"),
        h("wendy-pw"),
    )
}

fn server() -> Srv {
    let dir = tempfile::tempdir().unwrap();
    let mut st = AppState::new(
        &dir.path().join("data"),
        sparkles::store::StoreOptions::default(),
        Duration::from_secs(30),
    )
    .unwrap();
    let cfg = dir.path().join("auth.toml");
    std::fs::write(&cfg, auth_config()).unwrap();
    st.auth = Some(Arc::new(
        sparkles_runtime::auth::Auth::open(&cfg, dir.path())
            .unwrap()
            .0,
    ));
    sparkles_runtime::settings::server::start(&mut st, None, &Default::default()).unwrap();
    // mail goes to a local test server whose certificate the test CA signs
    st.outbound.allow_private = true;
    st.outbound.tls.extra_roots_pem = Some(crate::runtime_tests::notify::TEST_CA.to_vec());
    let st = Arc::new(st);
    sparkles_runtime::watches::install(&st);
    st.create("ds", DbType::Persistent).unwrap();
    st.create("pds", DbType::Persistent).unwrap();
    st.create("cds", DbType::Persistent).unwrap();
    st.set_phase(sparkles_runtime::obs::Phase::Ready);
    let app = crate::router(st.clone());
    Srv {
        _dir: dir,
        st,
        app,
        f: Followers::default(),
    }
}

fn basic(user: &str) -> String {
    use base64::Engine;
    format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!("{user}:{user}-pw"))
    )
}

impl Srv {
    async fn call(&self, method: &str, uri: &str, user: &str, body: J) -> (StatusCode, J) {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .extension(ConnectInfo(Peer::Tcp("127.0.0.2:1".parse().unwrap())))
            .header("authorization", basic(user));
        let body = if body.is_null() {
            Body::empty()
        } else {
            req = req.header("content-type", "application/json");
            Body::from(body.to_string())
        };
        let res = self
            .app
            .clone()
            .oneshot(req.body(body).unwrap())
            .await
            .unwrap();
        let s = res.status();
        let b = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        (s, serde_json::from_slice(&b).unwrap_or(J::Null))
    }

    /// A request through the trusted proxy as account `user` with `groups`, and with
    /// the verified address `email` when there is one.
    async fn proxied(
        &self,
        uri: &str,
        user: &str,
        groups: &str,
        email: Option<&str>,
    ) -> StatusCode {
        let mut req = Request::builder()
            .method("GET")
            .uri(uri)
            .extension(ConnectInfo(Peer::Tcp("127.0.0.3:1".parse().unwrap())))
            .header("x-user", user)
            .header("x-groups", groups);
        if let Some(e) = email {
            req = req.header("x-email", e);
        }
        let res = self
            .app
            .clone()
            .oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap();
        res.status()
    }

    /// Run the follower once.
    async fn follow(&mut self) {
        let st = self.st.clone();
        let mut f = std::mem::take(&mut self.f);
        self.f = tokio::task::spawn_blocking(move || {
            f.step(&st);
            f
        })
        .await
        .unwrap();
    }

    /// Run a SPARQL update on `branch` as `user`, which the commit records as its author.
    async fn update(&self, user: &str, branch: &str, u: &str) {
        self.update_in("ds", user, branch, u).await;
    }

    async fn update_in(&self, ds: &str, user: &str, branch: &str, u: &str) {
        let s = self.try_update(ds, user, branch, u).await;
        assert!(s.is_success(), "update {u}: {s}");
    }

    async fn try_update(&self, ds: &str, user: &str, branch: &str, u: &str) -> StatusCode {
        let req = Request::builder()
            .method("POST")
            .uri(format!("/{ds}/update?branch={branch}"))
            .extension(ConnectInfo(Peer::Tcp("127.0.0.2:1".parse().unwrap())))
            .header("authorization", basic(user))
            .header("content-type", "application/sparql-update")
            .body(Body::from(u.to_string()))
            .unwrap();
        self.app.clone().oneshot(req).await.unwrap().status()
    }

    async fn watch(&self, user: &str, body: J) -> J {
        let (s, v) = self
            .call("POST", "/api/v1/server/watches", user, body)
            .await;
        assert_eq!(s, StatusCode::CREATED, "{v}");
        v
    }

    /// Run the follower, then answer the commits watch `id` matched, oldest first.
    async fn matched(&mut self, user: &str, id: &str) -> Vec<J> {
        let st = self.st.clone();
        let mut f = std::mem::take(&mut self.f);
        let f = tokio::task::spawn_blocking(move || {
            f.step(&st);
            f
        })
        .await
        .unwrap();
        self.f = f;
        let (s, v) = self
            .call(
                "GET",
                &format!("/api/v1/server/watches/{id}/matches"),
                user,
                J::Null,
            )
            .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        let mut m = v["matches"].as_array().unwrap().clone();
        m.reverse();
        m
    }

    fn head(&self) -> u64 {
        self.st.datasets()["ds"].store.snapshot().commit
    }
}

fn sub(c: &str, p: &str) -> String {
    format!("INSERT DATA {{ GRAPH <{G}> {{ <{c}> <{RDFS}subClassOf> <{p}> }} }}")
}

fn label(c: &str, l: &str) -> String {
    format!("INSERT DATA {{ GRAPH <{G}> {{ <{c}> <{RDFS}label> \"{l}\" }} }}")
}

fn commits(m: &[J]) -> Vec<u64> {
    m.iter().map(|x| x["commit"].as_u64().unwrap()).collect()
}

#[tokio::test]
async fn an_entity_watch_matches_commits_that_name_it() {
    let mut s = server();
    s.update("alice", "main", &label("urn:a", "A")).await;
    let w = s
        .watch(
            "bob",
            json!({"dataset": "ds", "graph": G, "entity": "urn:a"}),
        )
        .await;
    let id = w["id"].as_str().unwrap();
    assert_eq!(w["since"], s.head());
    s.update("alice", "main", &label("urn:a", "A2")).await;
    let named = s.head();
    // another entity, and the entity in another graph
    s.update("alice", "main", &label("urn:b", "B")).await;
    s.update(
        "alice",
        "main",
        "INSERT DATA { GRAPH <urn:g:other> { <urn:a> <urn:p> 1 } }",
    )
    .await;
    // the entity as object, by its owner
    s.update(
        "bob",
        "main",
        &format!("INSERT DATA {{ GRAPH <{G}> {{ <urn:c> <urn:refers> <urn:a> }} }}"),
    )
    .await;
    let own = s.head();
    let m = s.matched("bob", id).await;
    assert_eq!(commits(&m), vec![named, own]);
    assert_eq!(m[0]["members"], json!(["urn:a"]));
    assert_eq!(m[0]["author"], "user:alice");
    assert_eq!(m[0]["exact"], true);
    assert!(m[0].get("own").is_none());
    assert_eq!(m[1]["own"], true);
    // the list counts them unread until marked read
    let (_, l) = s
        .call("GET", "/api/v1/server/watches", "bob", J::Null)
        .await;
    assert_eq!(l["unread"], 2);
    let (st, _) = s
        .call(
            "POST",
            &format!("/api/v1/server/watches/{id}/seen"),
            "bob",
            json!({"commit": named}),
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    // a lower value does not move it back
    s.call(
        "POST",
        &format!("/api/v1/server/watches/{id}/seen"),
        "bob",
        json!({"commit": 1}),
    )
    .await;
    let (_, l) = s
        .call("GET", "/api/v1/server/watches", "bob", J::Null)
        .await;
    assert_eq!(l["unread"], 1);
    assert_eq!(l["watches"][0]["seen"], named);
    // the same watch again is the same watch
    let (st, again) = s
        .call(
            "POST",
            "/api/v1/server/watches",
            "bob",
            json!({"dataset": "ds", "graph": G, "entity": "urn:a"}),
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(again["id"], id);
    // another user neither lists nor reads it
    let (_, l) = s
        .call("GET", "/api/v1/server/watches", "alice", J::Null)
        .await;
    assert_eq!(l["watches"], json!([]));
    let (st, _) = s
        .call(
            "GET",
            &format!("/api/v1/server/watches/{id}/matches"),
            "alice",
            J::Null,
        )
        .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, _) = s
        .call(
            "DELETE",
            &format!("/api/v1/server/watches/{id}"),
            "alice",
            J::Null,
        )
        .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, _) = s
        .call(
            "DELETE",
            &format!("/api/v1/server/watches/{id}"),
            "bob",
            J::Null,
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn a_subtree_watch_follows_moves_in_and_out() {
    let mut s = server();
    s.update("alice", "main", &sub("urn:b", "urn:root")).await;
    s.update("alice", "main", &sub("urn:c", "urn:b")).await;
    s.update("alice", "main", &sub("urn:x", "urn:other")).await;
    let w = s
        .watch(
            "bob",
            json!({"dataset": "ds", "graph": G, "entity": "urn:root", "scope": "subtree"}),
        )
        .await;
    let id = w["id"].as_str().unwrap().to_string();
    // a grandchild's label
    s.update("alice", "main", &label("urn:c", "C")).await;
    let c1 = s.head();
    // outside the subtree
    s.update("alice", "main", &label("urn:x", "X")).await;
    // into the subtree, then out again, before the follower runs
    s.update(
        "alice",
        "main",
        &format!(
            "DELETE DATA {{ GRAPH <{G}> {{ <urn:x> <{RDFS}subClassOf> <urn:other> }} }}; {}",
            sub("urn:x", "urn:c")
        ),
    )
    .await;
    let into = s.head();
    s.update("alice", "main", &label("urn:x", "X2")).await;
    let inside = s.head();
    s.update(
        "alice",
        "main",
        &format!("DELETE DATA {{ GRAPH <{G}> {{ <urn:x> <{RDFS}subClassOf> <urn:c> }} }}"),
    )
    .await;
    let out = s.head();
    s.update("alice", "main", &label("urn:x", "X3")).await;
    let m = s.matched("bob", &id).await;
    assert_eq!(commits(&m), vec![c1, into, inside, out]);
    assert_eq!(m[0]["members"], json!(["urn:c"]));
    assert!(
        m[1]["members"]
            .as_array()
            .unwrap()
            .contains(&json!("urn:x"))
    );
    // a change to the root itself matches too
    s.update("alice", "main", &label("urn:root", "R")).await;
    let root = s.head();
    let m = s.matched("bob", &id).await;
    assert_eq!(*commits(&m).last().unwrap(), root);
    // deleting a class in the subtree matches
    s.update(
        "alice",
        "main",
        &format!("DELETE DATA {{ GRAPH <{G}> {{ <urn:c> <{RDFS}subClassOf> <urn:b> }} }}"),
    )
    .await;
    let gone = s.head();
    let m = s.matched("bob", &id).await;
    assert_eq!(*commits(&m).last().unwrap(), gone);
}

#[tokio::test]
async fn a_depth_limit_keeps_deeper_classes_out() {
    let mut s = server();
    s.update("alice", "main", &sub("urn:b", "urn:root")).await;
    s.update("alice", "main", &sub("urn:c", "urn:b")).await;
    let w = s
        .watch(
            "bob",
            json!({"dataset": "ds", "graph": G, "entity": "urn:root", "scope": "subtree", "depth": 1}),
        )
        .await;
    let id = w["id"].as_str().unwrap().to_string();
    s.update("alice", "main", &label("urn:c", "C")).await;
    s.update("alice", "main", &label("urn:b", "B")).await;
    let b = s.head();
    let m = s.matched("bob", &id).await;
    assert_eq!(commits(&m), vec![b]);
    let (st, _) = s
        .call(
            "POST",
            "/api/v1/server/watches",
            "bob",
            json!({"dataset": "ds", "entity": "urn:root", "depth": 2}),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "depth needs the subtree scope");
}

#[tokio::test]
async fn a_large_commit_is_one_summary_entry() {
    let mut s = server();
    let (st, v) = s
        .call(
            "PATCH",
            "/api/v1/server/settings/notifications",
            "alice",
            json!({"watches": {"largeCommit": 2}}),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{v}");
    s.update("alice", "main", &sub("urn:b", "urn:root")).await;
    let w = s
        .watch(
            "bob",
            json!({"dataset": "ds", "graph": G, "entity": "urn:root", "scope": "subtree"}),
        )
        .await;
    let id = w["id"].as_str().unwrap().to_string();
    let many: String = (0..5)
        .map(|i| format!("<urn:k{i}> <{RDFS}subClassOf> <urn:b> . "))
        .collect();
    s.update(
        "alice",
        "main",
        &format!("INSERT DATA {{ GRAPH <{G}> {{ {many} }} }}"),
    )
    .await;
    let m = s.matched("bob", &id).await;
    assert_eq!(m.len(), 1);
    assert_eq!(m[0]["summary"], true);
    assert_eq!(m[0]["count"], 6, "five new classes and their parent");
    assert!(m[0].get("members").is_none());
}

#[tokio::test]
async fn watches_follow_a_renamed_branch_and_go_with_a_deleted_one() {
    let mut s = server();
    let main = s.st.datasets()["ds"].clone();
    main.store
        .create_branch("dev", &Default::default())
        .unwrap();
    let w = s
        .watch(
            "bob",
            json!({"dataset": "ds", "branch": "dev", "graph": G, "entity": "urn:a"}),
        )
        .await;
    let id = w["id"].as_str().unwrap().to_string();
    main.store.rename_branch("dev", "next").unwrap();
    s.st.renamed_branch(&main, "dev", "next");
    s.update("alice", "next", &label("urn:a", "A")).await;
    let m = s.matched("bob", &id).await;
    assert_eq!(m.len(), 1);
    let (_, l) = s
        .call("GET", "/api/v1/server/watches", "bob", J::Null)
        .await;
    assert_eq!(l["watches"][0]["branch"], "next");
    // a branch made again under the old name is another branch
    main.store
        .create_branch("dev", &Default::default())
        .unwrap();
    main.store.delete_branch("next", true).unwrap();
    let st = s.st.clone();
    let mut f = std::mem::take(&mut s.f);
    tokio::task::spawn_blocking(move || f.step(&st))
        .await
        .unwrap();
    let (_, l) = s
        .call("GET", "/api/v1/server/watches", "bob", J::Null)
        .await;
    assert_eq!(l["watches"], json!([]));
}

#[tokio::test]
async fn access_decides_what_can_be_watched_and_listed() {
    let mut s = server();
    // erin reads only urn:g:open
    let (st, _) = s
        .call(
            "POST",
            "/api/v1/server/watches",
            "erin",
            json!({"dataset": "ds", "graph": G, "entity": "urn:a"}),
        )
        .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let w = s
        .watch(
            "erin",
            json!({"dataset": "ds", "graph": "urn:g:open", "entity": "urn:a"}),
        )
        .await;
    assert_eq!(w["graph"], "urn:g:open");
    // protections that depend on the data are refused, as the change feed refuses them
    let (st, v) = s
        .call(
            "POST",
            "/api/v1/server/watches",
            "pat",
            json!({"dataset": "cds", "graph": G, "entity": "urn:a"}),
        )
        .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(v["code"], "watch-unsupported-protections", "{v}");
    // no dataset of that name for a caller without access
    let (st, _) = s
        .call(
            "POST",
            "/api/v1/server/watches",
            "erin",
            json!({"dataset": "nope", "entity": "urn:a"}),
        )
        .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    // a watch of an owner that no longer exists matches nothing
    let ghost = Owner::named(Kind::User, "ghost");
    let ds = s.st.datasets()["ds"].clone();
    let (gw, _) =
        s.st.watches
            .create(
                &s.st,
                &ghost,
                NewWatch {
                    dataset: "ds".into(),
                    branch: "main".into(),
                    branch_id: ds.store.branch_id(),
                    graph: Some(G.into()),
                    entity: "urn:a".into(),
                    scope: Scope::Entity,
                    depth: None,
                    mail_own: None,
                    head: s.head(),
                },
                Utc::now(),
            )
            .unwrap();
    s.update("alice", "main", &label("urn:a", "A")).await;
    let _ = s.matched("erin", w["id"].as_str().unwrap()).await;
    let (ws, _, _) = s.st.watches.snapshot(&s.st).unwrap();
    let g = ws.iter().find(|x| x.id == gw.id).unwrap();
    assert!(g.matches.is_empty());
}

#[tokio::test]
async fn a_protected_owner_matches_only_the_changes_it_sees() {
    const SKOS: &str = "http://www.w3.org/2004/02/skos/core#";
    let mut s = server();
    let body = |entity: &str, scope: &str| json!({"dataset": "pds", "graph": G, "entity": entity, "scope": scope});
    let mut ids = Vec::new();
    for user in ["pat", "alice"] {
        for (entity, scope) in [("urn:a", "entity"), ("urn:top", "subtree")] {
            let w = s.watch(user, body(entity, scope)).await;
            ids.push(w["id"].as_str().unwrap().to_string());
        }
    }
    let insert = |t: &str| format!("INSERT DATA {{ GRAPH <{G}> {{ {t} }} }}");
    let mut at = Vec::new();
    for t in [
        // hidden: a change of a hidden predicate
        "<urn:a> <urn:secret> \"x\"".to_string(),
        format!("<urn:a> <{RDFS}label> \"A\""),
        // hidden: a hierarchy triple, so that the subtree does not hold the concept yet
        format!("<urn:top> <{SKOS}narrower> <urn:kid>"),
        format!("<urn:kid> <{RDFS}label> \"Kid\""),
        // the same edge stated with a predicate that pat reads
        format!("<urn:kid> <{SKOS}broader> <urn:top>"),
        format!("<urn:kid> <{RDFS}label> \"Kid 2\""),
    ] {
        s.update_in("pds", "alice", "main", &insert(&t)).await;
        at.push(s.st.datasets()["pds"].store.snapshot().commit);
    }
    let m = s.matched("pat", &ids[0]).await;
    assert_eq!(commits(&m), vec![at[1]]);
    assert!(m[0].get("view").is_none(), "{}", m[0]);
    let m = s.matched("pat", &ids[1]).await;
    assert_eq!(commits(&m), vec![at[4], at[5]]);
    // an owner without protections matches every one of them
    assert_eq!(commits(&s.matched("alice", &ids[2]).await), at[..2]);
    assert_eq!(commits(&s.matched("alice", &ids[3]).await), at[2..]);
    let saved = std::fs::read_to_string(s.st.data_dir.join(FILE)).unwrap();
    assert!(saved.contains("\"format\": 3"), "{saved}");
}

/// Dog is below Pet only through the definition of Pet, which a reasoner reads.
#[cfg(feature = "ontology")]
async fn pets(s: &Srv) {
    s.update(
        "alice",
        "main",
        &format!(
            "PREFIX owl: <http://www.w3.org/2002/07/owl#> PREFIX rdfs: <{RDFS}>
             INSERT DATA {{ GRAPH <{G}> {{
               <urn:Pet> a owl:Class ; owl:equivalentClass
                 [ a owl:Restriction ; owl:onProperty <urn:hasOwner> ; owl:someValuesFrom <urn:Person> ] .
               <urn:hasOwner> a owl:ObjectProperty . <urn:Person> a owl:Class .
               <urn:Dog> a owl:Class ; rdfs:subClassOf
                 [ a owl:Restriction ; owl:onProperty <urn:hasOwner> ; owl:someValuesFrom <urn:Person> ] .
               <urn:Puppy> a owl:Class ; rdfs:subClassOf <urn:Dog> .
               <urn:Rock> a owl:Class .
             }} }}"
        ),
    )
    .await;
}

#[cfg(feature = "ontology")]
async fn classify_pets(s: &Srv) {
    let (st, v) = s
        .call(
            "POST",
            &format!("/api/v1/datasets/ds/ontology/classify?graph={G}"),
            "alice",
            json!({}),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{v}");
}

#[cfg(feature = "ontology")]
#[tokio::test]
async fn an_inferred_watch_follows_the_kept_classification() {
    let mut s = server();
    let body =
        |scope: &str| json!({"dataset": "ds", "graph": G, "entity": "urn:Pet", "scope": scope});
    pets(&s).await;
    let inferred = s.watch("bob", body("inferred")).await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let subtree = s.watch("bob", body("subtree")).await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let mut near = body("inferred");
    near["depth"] = json!(1);
    let near = s.watch("bob", near).await["id"]
        .as_str()
        .unwrap()
        .to_string();
    // nothing is classified yet, so the asserted hierarchy alone is followed
    s.update("alice", "main", &label("urn:Dog", "Dog")).await;
    assert!(s.matched("bob", &inferred).await.is_empty());
    classify_pets(&s).await;
    s.update("alice", "main", &label("urn:Dog", "Hound")).await;
    let dog = s.head();
    // the asserted edge under Dog continues the inferred one above it
    s.update("alice", "main", &label("urn:Puppy", "Puppy"))
        .await;
    let puppy = s.head();
    s.update("alice", "main", &label("urn:Rock", "Rock")).await;
    let m = s.matched("bob", &inferred).await;
    assert_eq!(commits(&m), vec![dog, puppy]);
    assert_eq!(m[0]["members"], json!(["urn:Dog"]));
    assert_eq!(m[0]["inferred"], true);
    assert_eq!(commits(&s.matched("bob", &near).await), vec![dog]);
    assert!(s.matched("bob", &subtree).await.is_empty());
    // a class placed below the entity by assertion as well is no inference
    s.update("alice", "main", &sub("urn:Cat", "urn:Pet")).await;
    let m = s.matched("bob", &inferred).await;
    assert_eq!(m.len(), 3);
    assert!(m[2].get("inferred").is_none(), "{}", m[2]);
    // the classification reads the whole dataset, which erin does not
    let (st, v) = s
        .call(
            "POST",
            "/api/v1/server/watches",
            "erin",
            json!({"dataset": "ds", "graph": "urn:g:open", "entity": "urn:a", "scope": "inferred"}),
        )
        .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(v["code"], "watch-unsupported-scope", "{v}");
}

/// A grant that writes only some graphs restricts no read, so its owner follows the kept
/// classification like any other reader of the whole dataset.
#[cfg(feature = "ontology")]
#[tokio::test]
async fn limited_writes_do_not_refuse_the_inferred_scope() {
    let mut s = server();
    pets(&s).await;
    classify_pets(&s).await;
    let w = s
        .watch(
            "wendy",
            json!({"dataset": "ds", "graph": G, "entity": "urn:Pet", "scope": "inferred"}),
        )
        .await;
    let id = w["id"].as_str().unwrap().to_string();
    // the grant writes its graph and refuses another
    s.update("wendy", "main", &label("urn:Rock", "Rock")).await;
    let other = "INSERT DATA { <urn:a> <urn:p> 1 }";
    let st = s.try_update("ds", "wendy", "main", other).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    s.update("alice", "main", &label("urn:Dog", "Hound")).await;
    let m = s.matched("wendy", &id).await;
    assert_eq!(commits(&m), vec![s.head()]);
    assert_eq!(m[0]["inferred"], true);
}

/// Put a kept classification of a newer release where this one reads the first slot.
#[cfg(feature = "ontology")]
fn unreadable_classification(s: &Srv) -> std::path::PathBuf {
    let ds = s.st.datasets()["ds"].clone();
    let dir = ds.store.root().unwrap().join("kept-classification");
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("terminology-default.bin");
    let mut bytes = b"SPKCLSF\0".to_vec();
    bytes.extend_from_slice(&99u32.to_le_bytes());
    std::fs::write(&file, bytes).unwrap();
    file
}

#[cfg(feature = "ontology")]
#[tokio::test]
async fn a_classification_that_cannot_be_read_holds_the_commits_back() {
    let mut s = server();
    pets(&s).await;
    let mut ids = Vec::new();
    for (entity, scope) in [("urn:Pet", "inferred"), ("urn:Dog", "entity")] {
        let body = json!({"dataset": "ds", "graph": G, "entity": entity, "scope": scope});
        let w = s.watch("bob", body).await;
        ids.push(w["id"].as_str().unwrap().to_string());
    }
    let file = unreadable_classification(&s);
    // one that was cut short holds the commits as one of a newer release does
    std::fs::write(&file, b"SPKCLSF").unwrap();
    s.update("alice", "main", &label("urn:Dog", "Hound")).await;
    let dog = s.head();
    for _ in 0..2 {
        for id in &ids {
            assert!(s.matched("bob", id).await.is_empty());
        }
    }
    // the commit is read again once a classification answers, and nothing is lost
    std::fs::remove_file(file).unwrap();
    classify_pets(&s).await;
    let m = s.matched("bob", &ids[0]).await;
    assert_eq!(commits(&m), vec![dog]);
    assert_eq!(
        (&m[0]["exact"], &m[0]["inferred"]),
        (&json!(true), &json!(true))
    );
    assert_eq!(commits(&s.matched("bob", &ids[1]).await), vec![dog]);
}

#[cfg(feature = "ontology")]
#[tokio::test]
async fn a_classification_that_stays_unreadable_leaves_an_unverified_match() {
    let mut s = server();
    s.f.set_hold(Duration::ZERO);
    pets(&s).await;
    let mut ids = Vec::new();
    for (entity, scope) in [("urn:Pet", "inferred"), ("urn:Dog", "entity")] {
        let body = json!({"dataset": "ds", "graph": G, "entity": entity, "scope": scope});
        let w = s.watch("bob", body).await;
        ids.push(w["id"].as_str().unwrap().to_string());
    }
    let file = unreadable_classification(&s);
    s.update("alice", "main", &label("urn:Dog", "Hound")).await;
    let dog = s.head();
    s.update("alice", "main", &label("urn:Rock", "Rock")).await;
    let last = s.head();
    // one entry stands for the stretch, and the other watches go on
    let m = s.matched("bob", &ids[0]).await;
    assert_eq!(commits(&m), vec![last]);
    assert_eq!(m[0]["exact"], false);
    assert_eq!(commits(&s.matched("bob", &ids[1]).await), vec![dog]);
    std::fs::remove_file(file).unwrap();
    classify_pets(&s).await;
    s.update("alice", "main", &label("urn:Dog", "Dog")).await;
    let m = s.matched("bob", &ids[0]).await;
    assert_eq!(commits(&m), vec![last, s.head()]);
    assert_eq!(m[1]["inferred"], true);
}

/// A hierarchy past its bound is dropped and leaves its names behind, so the follower
/// starts again at each step, and the wait for a classification still ends.
#[cfg(feature = "ontology")]
#[tokio::test]
async fn the_wait_for_a_classification_ends_when_the_hierarchy_is_over_its_bound() {
    const WAIT: Duration = Duration::from_secs(1);
    let mut s = server();
    s.f.set_hold(WAIT);
    let many: String = (0..=sparkles_runtime::watches::MAX_GRAPH_EDGES)
        .map(|i| format!("<urn:n{i}> <{RDFS}subClassOf> <urn:top> . "))
        .collect();
    s.update(
        "alice",
        "main",
        &format!("INSERT DATA {{ GRAPH <{G}> {{ {many} }} }}"),
    )
    .await;
    let mut ids = Vec::new();
    for (entity, scope) in [("urn:Pet", "inferred"), ("urn:Dog", "entity")] {
        let body = json!({"dataset": "ds", "graph": G, "entity": entity, "scope": scope});
        let w = s.watch("bob", body).await;
        ids.push(w["id"].as_str().unwrap().to_string());
    }
    unreadable_classification(&s);
    s.update("alice", "main", &label("urn:Dog", "Hound")).await;
    let dog = s.head();
    assert!(s.matched("bob", &ids[1]).await.is_empty());
    assert!(s.f.names() > 64, "the next step starts the follower again");
    tokio::time::sleep(WAIT).await;
    assert_eq!(commits(&s.matched("bob", &ids[1]).await), vec![dog]);
    let m = s.matched("bob", &ids[0]).await;
    assert_eq!(commits(&m), vec![dog]);
    assert_eq!(m[0]["exact"], false);
}

#[cfg(feature = "ontology")]
#[tokio::test]
async fn an_asserted_match_is_not_exact_without_the_classification() {
    let mut s = server();
    s.f.set_hold(Duration::ZERO);
    pets(&s).await;
    let mut ids = Vec::new();
    for scope in ["inferred", "subtree"] {
        let body = json!({"dataset": "ds", "graph": G, "entity": "urn:Pet", "scope": scope});
        let w = s.watch("bob", body).await;
        ids.push(w["id"].as_str().unwrap().to_string());
    }
    unreadable_classification(&s);
    // Pet is the entity, and only the classification places Dog below it
    let both = format!(
        "INSERT DATA {{ GRAPH <{G}> {{ <urn:Pet> <{RDFS}label> \"Pet\" . <urn:Dog> <{RDFS}label> \"Dog\" }} }}"
    );
    s.update("alice", "main", &both).await;
    for (id, exact) in ids.iter().zip([false, true]) {
        let m = s.matched("bob", id).await;
        assert_eq!(commits(&m), vec![s.head()]);
        assert_eq!(m[0]["members"], json!(["urn:Pet"]));
        assert_eq!(m[0]["exact"], exact);
    }
}

#[cfg(feature = "ontology")]
#[tokio::test]
async fn an_unverified_match_is_mailed_unless_every_commit_is_the_owners() {
    let mut s = server();
    s.f.set_hold(Duration::ZERO);
    mailing(&s, 9).await;
    pets(&s).await;
    let body = json!({"dataset": "ds", "graph": G, "entity": "urn:Pet", "scope": "inferred"});
    let id = s.watch("bob", body).await["id"]
        .as_str()
        .unwrap()
        .to_string();
    unreadable_classification(&s);
    for l in ["Rock", "Stone"] {
        s.update("bob", "main", &label("urn:Rock", l)).await;
    }
    let own = s.head();
    let m = s.matched("bob", &id).await;
    assert_eq!(commits(&m), vec![own]);
    assert_eq!(
        (&m[0]["own"], &m[0]["author"]),
        (&json!(true), &json!("user:bob"))
    );
    assert!(s.st.watches.batches.waiting().is_empty());
    // the last commit is bob's, and the one before it is not
    s.update("alice", "main", &label("urn:Dog", "Hound")).await;
    s.update("bob", "main", &label("urn:Rock", "Pebble")).await;
    let last = s.head();
    let m = s.matched("bob", &id).await;
    assert_eq!(commits(&m), vec![own, last]);
    assert_eq!(m[1]["exact"], false);
    assert!(m[1].get("own").is_none(), "{}", m[1]);
    assert!(m[1].get("author").is_none(), "{}", m[1]);
    let batch = s.st.watches.batches.waiting().pop().unwrap();
    assert_eq!(batch.refs, vec![(id, last)]);
    assert!(build(&s, &batch, Utc::now()).is_ok());
}

#[cfg(feature = "ontology")]
#[tokio::test]
async fn a_commit_from_before_a_watch_does_not_author_its_unverified_match() {
    let mut s = server();
    s.f.set_hold(Duration::ZERO);
    mailing(&s, 9).await;
    pets(&s).await;
    // a watch made earlier has the follower read commits from before the inferred one
    let body = json!({"dataset": "ds", "graph": G, "entity": "urn:Person"});
    s.watch("bob", body).await;
    unreadable_classification(&s);
    s.update("alice", "main", &label("urn:Dog", "Hound")).await;
    let body = json!({"dataset": "ds", "graph": G, "entity": "urn:Pet", "scope": "inferred"});
    let id = s.watch("bob", body).await["id"]
        .as_str()
        .unwrap()
        .to_string();
    s.update("bob", "main", &label("urn:Rock", "Rock")).await;
    let m = s.matched("bob", &id).await;
    assert_eq!(commits(&m), vec![s.head()]);
    assert_eq!(m[0]["exact"], false);
    assert_eq!(m[0]["own"], true);
    assert_eq!(m[0]["author"], "user:bob");
    assert!(s.st.watches.batches.waiting().is_empty());
}

#[tokio::test]
async fn a_match_made_with_more_shown_is_withheld() {
    let mut s = server();
    let w = s
        .watch(
            "pat",
            json!({"dataset": "pds", "graph": G, "entity": "urn:a"}),
        )
        .await;
    let id = w["id"].as_str().unwrap().to_string();
    let pds = s.st.datasets()["pds"].clone();
    for l in ["1", "2", "3"] {
        s.update_in("pds", "alice", "main", &label("urn:a", l))
            .await;
    }
    let head = pds.store.snapshot().commit;
    // matches of commits made while pat had no protection, and another one
    let made = |commit: u64, view: Option<&str>| {
        (
            id.clone(),
            Match {
                commit,
                time: "2026-01-01T00:00:00Z".into(),
                author: None,
                members: vec!["urn:a".into()],
                count: 1,
                summary: false,
                partial: false,
                exact: true,
                own: false,
                inferred: false,
                view: view.map(str::to_string),
            },
        )
    };
    assert!(s.st.watches.record(
        &s.st,
        pds.store.branch_id(),
        head - 1,
        vec![made(head - 2, None), made(head - 1, Some("other"))],
        &BTreeMap::new(),
        ("pds", "main"),
        &[id.clone()].into(),
    ));
    let (_, v) = s
        .call("GET", "/api/v1/server/watches", "pat", J::Null)
        .await;
    assert_eq!(v["unread"], 0, "{v}");
    assert!(v["watches"][0].get("latest").is_none(), "{v}");
    // the follower's own match, made under pat's protection now, is listed
    assert_eq!(commits(&s.matched("pat", &id).await), vec![head]);
    let (_, v) = s
        .call("GET", "/api/v1/server/watches", "pat", J::Null)
        .await;
    assert_eq!(
        (&v["unread"], &v["watches"][0]["latest"]),
        (&json!(1), &json!(head))
    );
}

#[tokio::test]
async fn a_refused_file_is_left_as_it_is() {
    let s = server();
    let p = s.st.data_dir.join(FILE);
    std::fs::write(&p, r#"{"format": 99, "watches": []}"#).unwrap();
    let (st, v) = s
        .call("GET", "/api/v1/server/watches", "bob", J::Null)
        .await;
    assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(v["code"], "watches-unavailable");
    let (st, _) = s
        .call(
            "POST",
            "/api/v1/server/watches",
            "bob",
            json!({"dataset": "ds", "entity": "urn:a"}),
        )
        .await;
    assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        std::fs::read_to_string(&p).unwrap(),
        r#"{"format": 99, "watches": []}"#
    );
}

#[tokio::test]
async fn matches_and_cursors_survive_a_restart() {
    let mut s = server();
    let w = s
        .watch(
            "bob",
            json!({"dataset": "ds", "graph": G, "entity": "urn:a"}),
        )
        .await;
    let id = w["id"].as_str().unwrap().to_string();
    s.update("alice", "main", &label("urn:a", "A")).await;
    let first = s.head();
    assert_eq!(commits(&s.matched("bob", &id).await), vec![first]);
    // a new follower and a fresh read of the file, as after a restart
    s.f = Followers::default();
    s.st.watches.test_reset_inner();
    s.update("alice", "main", &label("urn:a", "A2")).await;
    let second = s.head();
    assert_eq!(commits(&s.matched("bob", &id).await), vec![first, second]);
    let saved = std::fs::read_to_string(s.st.data_dir.join(FILE)).unwrap();
    assert!(saved.contains("\"format\": 1"), "{saved}");
}

fn new_watch(s: &Srv, graph: &str, entity: &str) -> NewWatch {
    let ds = s.st.datasets()["ds"].clone();
    NewWatch {
        dataset: "ds".into(),
        branch: "main".into(),
        branch_id: ds.store.branch_id(),
        graph: Some(graph.into()),
        entity: entity.into(),
        scope: Scope::Entity,
        depth: None,
        mail_own: None,
        head: s.head(),
    }
}

fn user(name: &str) -> Owner {
    Owner::named(Kind::User, name)
}

#[tokio::test]
async fn a_watch_on_an_unreadable_graph_cannot_be_deleted_or_read() {
    let s = server();
    // erin reads only urn:g:open; a watch of hers on G, as a narrower token would see it
    let (w, _) =
        s.st.watches
            .create(&s.st, &user("erin"), new_watch(&s, G, "urn:a"), Utc::now())
            .unwrap();
    let (st, v) = s
        .call(
            "DELETE",
            &format!("/api/v1/server/watches/{}", w.id),
            "erin",
            J::Null,
        )
        .await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{v}");
    assert_eq!(v["code"], "watch-access-lost");
    let (ws, _, _) = s.st.watches.snapshot(&s.st).unwrap();
    assert!(ws.iter().any(|x| x.id == w.id));
}

#[tokio::test]
async fn a_renamed_branch_is_authorized_under_its_new_name_at_once() {
    let s = server();
    let main = s.st.datasets()["ds"].clone();
    main.store
        .create_branch("dev", &Default::default())
        .unwrap();
    let w = s
        .watch(
            "rita",
            json!({"dataset": "ds", "branch": "dev", "graph": G, "entity": "urn:a"}),
        )
        .await;
    let id = w["id"].as_str().unwrap();
    main.store.rename_branch("dev", "next").unwrap();
    s.st.renamed_branch(&main, "dev", "next");
    // rita's grant names dev, which no longer is this branch; the follower has not run
    let (_, l) = s
        .call("GET", "/api/v1/server/watches", "rita", J::Null)
        .await;
    assert_eq!(l["watches"], json!([]));
    let (st, _) = s
        .call(
            "GET",
            &format!("/api/v1/server/watches/{id}/matches"),
            "rita",
            J::Null,
        )
        .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_graph_made_after_its_watch_is_followed() {
    let mut s = server();
    s.update("alice", "main", &label("urn:z", "Z")).await;
    let w = s
        .watch(
            "bob",
            json!({"dataset": "ds", "graph": "urn:g:later", "entity": "urn:a"}),
        )
        .await;
    let id = w["id"].as_str().unwrap().to_string();
    // a commit the follower reads binds the generation before the graph exists
    s.update("alice", "main", &label("urn:z", "Z2")).await;
    assert!(s.matched("bob", &id).await.is_empty());
    s.update(
        "alice",
        "main",
        "INSERT DATA { GRAPH <urn:g:later> { <urn:a> <urn:p> 1 } }",
    )
    .await;
    let made = s.head();
    assert_eq!(commits(&s.matched("bob", &id).await), vec![made]);
}

#[tokio::test]
async fn the_first_hierarchy_edge_after_a_subtree_watch_is_followed() {
    let mut s = server();
    s.update("alice", "main", &label("urn:root", "Root")).await;
    let w = s
        .watch(
            "bob",
            json!({"dataset": "ds", "graph": G, "entity": "urn:root", "scope": "subtree"}),
        )
        .await;
    let id = w["id"].as_str().unwrap().to_string();
    s.update("alice", "main", &label("urn:z", "Z")).await;
    assert!(s.matched("bob", &id).await.is_empty());
    // the store has no subClassOf until now
    s.update("alice", "main", &sub("urn:c", "urn:root")).await;
    let edge = s.head();
    s.update("alice", "main", &label("urn:c", "C")).await;
    let below = s.head();
    assert_eq!(commits(&s.matched("bob", &id).await), vec![edge, below]);
}

#[tokio::test]
async fn a_watch_made_from_an_older_head_reads_the_commits_after_it() {
    let mut s = server();
    let a = s
        .watch(
            "bob",
            json!({"dataset": "ds", "graph": G, "entity": "urn:a"}),
        )
        .await;
    let a = a["id"].as_str().unwrap().to_string();
    // the request that makes the second watch read the head before this commit
    let n = new_watch(&s, G, "urn:b");
    s.update("alice", "main", &label("urn:b", "B")).await;
    let named = s.head();
    let _ = s.matched("bob", &a).await;
    let (_, cursors, _) = s.st.watches.snapshot(&s.st).unwrap();
    assert_eq!(cursors[&n.branch_id], named);
    let (b, _) =
        s.st.watches
            .create(&s.st, &user("bob"), n, Utc::now())
            .unwrap();
    assert_eq!(commits(&s.matched("bob", &b.id).await), vec![named]);
}

#[tokio::test]
async fn a_dataset_that_is_draining_after_a_rename_keeps_its_watches() {
    let mut s = server();
    let w = s
        .watch(
            "alice",
            json!({"dataset": "ds", "graph": G, "entity": "urn:a"}),
        )
        .await;
    let id = w["id"].as_str().unwrap().to_string();
    s.st.rename("ds", "ds2").unwrap();
    {
        // a deletion of ds2 that waits for its holders, and may yet fail
        let _leaving = s.st.leave_for_tests("ds2");
        let st = s.st.clone();
        let mut f = std::mem::take(&mut s.f);
        s.f = tokio::task::spawn_blocking(move || {
            f.step(&st);
            f
        })
        .await
        .unwrap();
    }
    let (ws, _, _) = s.st.watches.snapshot(&s.st).unwrap();
    assert!(ws.iter().any(|x| x.id == id), "the watch was removed");
    // a new dataset under the old name does not hold the branch
    s.st.create("ds", DbType::Persistent).unwrap();
    s.update_in("ds2", "alice", "main", &label("urn:a", "A"))
        .await;
    let named = s.st.datasets()["ds2"].store.snapshot().commit;
    let st = s.st.clone();
    let mut f = std::mem::take(&mut s.f);
    s.f = tokio::task::spawn_blocking(move || {
        f.step(&st);
        f
    })
    .await
    .unwrap();
    let (ws, _, _) = s.st.watches.snapshot(&s.st).unwrap();
    let w = ws.iter().find(|x| x.id == id).expect("kept");
    assert_eq!(w.dataset, "ds2");
    assert_eq!(commits_of(w), vec![named]);
}

#[tokio::test]
async fn names_of_hierarchy_nodes_that_come_and_go_are_let_go() {
    let mut s = server();
    let w = s
        .watch(
            "bob",
            json!({"dataset": "ds", "graph": G, "entity": "urn:root", "scope": "subtree"}),
        )
        .await;
    let id = w["id"].as_str().unwrap().to_string();
    for i in 0..100 {
        s.update(
            "alice",
            "main",
            &sub(&format!("urn:n{i}"), &format!("urn:x{i}")),
        )
        .await;
        s.update(
            "alice",
            "main",
            &sub(&format!("urn:n{i}"), &format!("urn:x{i}")).replace("INSERT", "DELETE"),
        )
        .await;
        if i % 10 == 9 {
            assert!(s.matched("bob", &id).await.is_empty());
        }
    }
    assert!(s.matched("bob", &id).await.is_empty());
    assert!(s.f.names() <= 64, "{} names kept", s.f.names());
    s.update("alice", "main", &sub("urn:c", "urn:root")).await;
    s.update("alice", "main", &label("urn:c", "C")).await;
    let below = s.head();
    assert_eq!(commits(&s.matched("bob", &id).await).last(), Some(&below));
}

fn commits_of(w: &Watch) -> Vec<u64> {
    w.matches.iter().map(|m| m.commit).collect()
}

#[tokio::test]
async fn a_watch_the_run_did_not_know_holds_the_cursor_back() {
    let mut s = server();
    let a = s
        .watch(
            "bob",
            json!({"dataset": "ds", "graph": G, "entity": "urn:a"}),
        )
        .await;
    let _ = s.matched("bob", a["id"].as_str().unwrap()).await;
    let b = s
        .watch(
            "bob",
            json!({"dataset": "ds", "graph": G, "entity": "urn:b"}),
        )
        .await;
    s.update("alice", "main", &label("urn:b", "B")).await;
    let head = s.head();
    let bid = s.st.datasets()["ds"].store.branch_id();
    let known: std::collections::BTreeSet<String> = [a["id"].as_str().unwrap().to_string()].into();
    // a run that began before b existed finished at the head
    assert!(s.st.watches.record(
        &s.st,
        bid,
        head,
        vec![],
        &BTreeMap::new(),
        ("ds", "main"),
        &known
    ));
    let (_, cursors, _) = s.st.watches.snapshot(&s.st).unwrap();
    assert!(cursors[&bid] <= b["since"].as_u64().unwrap());
    assert_eq!(
        commits(&s.matched("bob", b["id"].as_str().unwrap()).await),
        vec![head]
    );
}

#[tokio::test]
async fn a_file_without_its_format_is_refused() {
    let s = server();
    let p = s.st.data_dir.join(FILE);
    std::fs::write(&p, r#"{"watches": []}"#).unwrap();
    let (st, _) = s
        .call("GET", "/api/v1/server/watches", "bob", J::Null)
        .await;
    assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(std::fs::read_to_string(&p).unwrap(), r#"{"watches": []}"#);
}

// ------------------------------------------------------------- mail to owners ------

/// Notifications on, with an email channel to the local server `port` that carries
/// watches and is also the target of every route.
async fn mailing(s: &Srv, port: u16) {
    let (st, v) = s
        .call(
            "PATCH",
            "/api/v1/server/settings/notifications",
            "alice",
            json!({
                "enabled": true,
                "channels": {"mail": {
                    "type": "email", "host": "127.0.0.1", "port": port, "tls": "starttls",
                    "from": "sparkles@example.org", "to": ["ops@example.org"], "watchers": true
                }},
                "routes": {"*": ["mail"]},
                "delivery": {"attempts": 2, "backoffSecs": 0.05, "maxBackoffSecs": 1, "timeoutSecs": 5},
            }),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{v}");
}

fn build(s: &Srv, b: &deliver::Batch, now: DateTime<Utc>) -> Result<(J, String), String> {
    deliver::build(
        &s.st,
        &sparkles_runtime::notify::settings(&s.st),
        b,
        "id-1",
        now,
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_batch_is_mailed_to_its_owner_alone() {
    use crate::runtime_tests::notify::{FakeSmtp, SmtpMode};
    let smtp = FakeSmtp::start(SmtpMode::Starttls, vec![]);
    let mut s = server();
    mailing(&s, smtp.port).await;
    let a = s
        .watch(
            "bob",
            json!({"dataset": "ds", "graph": G, "entity": "urn:a"}),
        )
        .await;
    let b = s
        .watch(
            "bob",
            json!({"dataset": "ds", "graph": G, "entity": "urn:b"}),
        )
        .await;
    s.update("alice", "main", &label("urn:a", "A")).await;
    let first = s.head();
    // bob's own commit is listed in the feed but not mailed
    s.update("bob", "main", &label("urn:b", "B")).await;
    s.update("alice", "main", &label("urn:b", "B2")).await;
    let third = s.head();
    s.follow().await;
    let waiting = s.st.watches.batches.waiting();
    assert_eq!(waiting.len(), 1, "one batch per owner and dataset");
    assert_eq!(
        waiting[0].refs,
        vec![
            (a["id"].as_str().unwrap().to_string(), first),
            (b["id"].as_str().unwrap().to_string(), third)
        ]
    );
    s.st.watches.batches.close_all();
    deliver::flush(&s.st);
    let got = tokio::task::spawn_blocking(move || smtp.wait(1))
        .await
        .unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].to, ["bob@example.org"]);
    let d = &got[0].data;
    assert!(d.contains("To: bob@example.org\r\n"), "{d}");
    assert!(!d.contains("ops@example.org"), "{d}");
    assert!(
        d.contains("Subject: Changes to 2 watched entities in ds\r\n"),
        "{d}"
    );
    assert!(d.contains("Event: entity.changed\r\n"), "{d}");
    assert!(d.contains("urn:a") && d.contains("urn:b"), "{d}");
    assert!(
        !d.contains(&format!("\"commit\": {}", third - 1)),
        "own commit mailed: {d}"
    );
}

#[tokio::test]
async fn a_watch_can_ask_for_mail_about_its_owners_own_commits() {
    let mut s = server();
    mailing(&s, 9).await;
    let body = |entity: &str, own: Option<bool>| {
        let mut b = json!({"dataset": "ds", "graph": G, "entity": entity});
        if let Some(o) = own {
            b["mailOwn"] = json!(o);
        }
        b
    };
    let a = s.watch("bob", body("urn:a", Some(true))).await;
    assert_eq!(a["mailOwn"], true);
    let b = s.watch("bob", body("urn:b", None)).await;
    assert_eq!(b["mailOwn"], false);
    let saved = std::fs::read_to_string(s.st.data_dir.join(FILE)).unwrap();
    assert!(saved.contains("\"format\": 3"), "{saved}");
    let id = a["id"].as_str().unwrap().to_string();
    s.update("bob", "main", &label("urn:a", "A")).await;
    let own = s.head();
    s.update("bob", "main", &label("urn:b", "B")).await;
    s.follow().await;
    let batch = s.st.watches.batches.waiting().pop().unwrap();
    assert_eq!(batch.refs, vec![(id.clone(), own)]);
    let (env, _) = build(&s, &batch, Utc::now()).unwrap();
    assert_eq!(env["data"]["watches"][0]["commits"][0]["commit"], own);
    // the same watch without the option is answered as it is
    let (st, v) = s
        .call("POST", "/api/v1/server/watches", "bob", body("urn:a", None))
        .await;
    assert_eq!((st, &v["mailOwn"]), (StatusCode::OK, &json!(true)));
    // and with it changed, which also holds for the mail that waits
    let (st, v) = s
        .call(
            "POST",
            "/api/v1/server/watches",
            "bob",
            body("urn:a", Some(false)),
        )
        .await;
    assert_eq!((st, &v["mailOwn"]), (StatusCode::OK, &json!(false)));
    assert_eq!(v["id"], id.as_str());
    assert!(build(&s, &batch, Utc::now()).is_err());
    let saved = std::fs::read_to_string(s.st.data_dir.join(FILE)).unwrap();
    assert!(saved.contains("\"format\": 1"), "{saved}");
}

#[tokio::test]
async fn nothing_waits_while_no_channel_carries_watches() {
    let mut s = server();
    let a = s
        .watch(
            "bob",
            json!({"dataset": "ds", "graph": G, "entity": "urn:a"}),
        )
        .await;
    s.update("alice", "main", &label("urn:a", "A")).await;
    assert_eq!(s.matched("bob", a["id"].as_str().unwrap()).await.len(), 1);
    assert!(s.st.watches.batches.waiting().is_empty());
}

#[tokio::test]
async fn a_batch_is_built_again_from_the_watches_at_each_attempt() {
    let mut s = server();
    mailing(&s, 9).await;
    let a = s
        .watch(
            "bob",
            json!({"dataset": "ds", "graph": G, "entity": "urn:a"}),
        )
        .await;
    let id = a["id"].as_str().unwrap().to_string();
    s.update("alice", "main", &label("urn:a", "A")).await;
    s.follow().await;
    let b = s.st.watches.batches.waiting().pop().unwrap();
    let (env, to) = build(&s, &b, Utc::now()).unwrap();
    assert_eq!(to, "bob@example.org");
    assert_eq!(env["type"], "entity.changed");
    assert_eq!(env["id"], "id-1");
    assert_eq!(env["dataset"], "ds");
    assert_eq!(env["data"]["watches"][0]["entity"], "urn:a");
    // the watch is removed before the attempt: nothing is left to send
    let (st, _) = s
        .call(
            "DELETE",
            &format!("/api/v1/server/watches/{id}"),
            "bob",
            J::Null,
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    assert!(build(&s, &b, Utc::now()).is_err());
}

#[tokio::test]
async fn a_user_without_an_address_is_not_mailed() {
    let mut s = server();
    mailing(&s, 9).await;
    // rita reads only dev and has no address in the configuration
    let main = s.st.datasets()["ds"].clone();
    main.store
        .create_branch("dev", &Default::default())
        .unwrap();
    let mut n = new_watch(&s, G, "urn:a");
    n.branch = "dev".into();
    n.branch_id = main.store.branch_id_of("dev").unwrap();
    s.st.watches
        .create(&s.st, &user("rita"), n, Utc::now())
        .unwrap();
    s.update("alice", "dev", &label("urn:a", "A")).await;
    s.follow().await;
    let b = s.st.watches.batches.waiting().pop().unwrap();
    let e = build(&s, &b, Utc::now()).unwrap_err();
    assert!(e.contains("no email"), "{e}");
}

#[tokio::test]
async fn a_proxy_account_is_mailed_only_at_a_verified_address_while_it_is_current() {
    let mut s = server();
    mailing(&s, 9).await;
    // the proxy vouches for pam, in staff, with a verified address
    assert_eq!(
        s.proxied("/$/ping", "pam", "staff", Some("pam@example.org"))
            .await,
        StatusCode::OK
    );
    let (w, _) =
        s.st.watches
            .create(
                &s.st,
                &Owner::named(Kind::Proxy, "pam"),
                new_watch(&s, G, "urn:a"),
                Utc::now(),
            )
            .unwrap();
    assert_eq!(w.owner.groups, ["staff"]);
    assert_eq!(w.owner.email.as_deref(), Some("pam@example.org"));
    s.update("alice", "main", &label("urn:a", "A")).await;
    s.follow().await;
    let b = s.st.watches.batches.waiting().pop().unwrap();
    let now = Utc::now();
    assert_eq!(build(&s, &b, now).unwrap().1, "pam@example.org");
    // not confirmed within identityMaxAgeDays (30)
    let e = build(&s, &b, now + chrono::TimeDelta::days(31)).unwrap_err();
    assert!(e.contains("30 days"), "{e}");
    // a request without the address header: no verified address any more
    s.proxied("/$/ping", "pam", "staff", None).await;
    let e = build(&s, &b, now).unwrap_err();
    assert!(e.contains("no verified address"), "{e}");
    // an account name that looks like an address is never used
    s.proxied("/$/ping", "pam", "staff", Some("not an address"))
        .await;
    assert!(build(&s, &b, now).is_err());
}

/// Server review finding 7: groups that a request on another route takes away are
/// recorded on the watches at once, so they authorize neither a waiting mail nor
/// later matches.
#[tokio::test]
async fn groups_a_proxy_takes_away_end_mail_and_matches() {
    let mut s = server();
    mailing(&s, 9).await;
    s.proxied("/$/ping", "pam", "staff", Some("pam@example.org"))
        .await;
    let (w, _) =
        s.st.watches
            .create(
                &s.st,
                &Owner::named(Kind::Proxy, "pam"),
                new_watch(&s, G, "urn:a"),
                Utc::now(),
            )
            .unwrap();
    s.update("alice", "main", &label("urn:a", "A")).await;
    s.follow().await;
    let b = s.st.watches.batches.waiting().pop().unwrap();
    assert!(build(&s, &b, Utc::now()).is_ok());
    // pam leaves staff, as a request to an unrelated route asserts
    s.proxied("/$/ping", "pam", "others", Some("pam@example.org"))
        .await;
    let e = build(&s, &b, Utc::now()).unwrap_err();
    assert!(e.contains("readable"), "{e}");
    s.update("alice", "main", &label("urn:a", "A2")).await;
    s.follow().await;
    let (ws, _, _) = s.st.watches.snapshot(&s.st).unwrap();
    let w = ws.iter().find(|x| x.id == w.id).unwrap();
    assert_eq!(w.owner.groups, ["others"]);
    assert_eq!(
        w.matches.len(),
        1,
        "a match under groups that were taken away"
    );
}

/// Review finding email-ui-r1 1: a dataset that has not opened yet may hold the branch.
#[tokio::test]
async fn a_watch_is_kept_while_a_dataset_has_not_opened() {
    let mut s = server();
    let w = s
        .watch(
            "bob",
            json!({"dataset": "ds", "graph": G, "entity": "urn:a"}),
        )
        .await;
    let id = w["id"].as_str().unwrap().to_string();
    assert!(s.st.delete("ds").unwrap());
    s.st.hold_for_startup("late", DbType::Persistent);
    s.follow().await;
    let kept = |s: &Srv| {
        s.st.watches
            .snapshot(&s.st)
            .unwrap()
            .0
            .iter()
            .any(|x| x.id == id)
    };
    assert!(kept(&s), "removed while a dataset had not opened");
    s.st.release_startup();
    s.follow().await;
    assert!(!kept(&s));
}

/// Review finding email-ui-r1 2: a vouching that comes while a watch is made reaches the
/// new watch.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_vouching_during_creation_reaches_the_new_watch() {
    let s = server();
    s.proxied("/$/ping", "pam", "staff", Some("pam@example.org"))
        .await;
    let st = s.st.clone();
    let handle: Arc<Mutex<Option<std::thread::JoinHandle<()>>>> = Arc::default();
    let h = handle.clone();
    *s.st.watches.before_create.lock() = Some(Box::new(move || {
        let st = st.clone();
        *h.lock() = Some(std::thread::spawn(move || {
            let who = Identity {
                kind: Kind::Proxy,
                name: "pam".into(),
                groups: vec!["others".into()],
                display_name: None,
            };
            st.watches
                .vouched(&st, &who, true, &EmailClaim::Unverified, Utc::now());
        }));
        std::thread::sleep(Duration::from_millis(200));
    }));
    let n = new_watch(&s, G, "urn:a");
    let st = s.st.clone();
    let (w, _) = tokio::task::spawn_blocking(move || {
        st.watches
            .create(&st, &Owner::named(Kind::Proxy, "pam"), n, Utc::now())
            .unwrap()
    })
    .await
    .unwrap();
    *s.st.watches.before_create.lock() = None;
    let t = handle.lock().take().unwrap();
    tokio::task::spawn_blocking(move || t.join().unwrap())
        .await
        .unwrap();
    let (ws, _, _) = s.st.watches.snapshot(&s.st).unwrap();
    let saved = ws.iter().find(|x| x.id == w.id).unwrap();
    assert_eq!(saved.owner.groups, ["others"]);
    assert_eq!(saved.owner.email, None);
}

/// Review finding email-ui-r1 3: a revocation that cannot be saved still ends mail at
/// once, and the next vouching saves it.
#[cfg(unix)]
#[tokio::test]
async fn a_revocation_that_cannot_be_saved_still_ends_mail() {
    use std::os::unix::fs::PermissionsExt;
    let mut s = server();
    mailing(&s, 9).await;
    s.proxied("/$/ping", "pam", "staff", Some("pam@example.org"))
        .await;
    s.st.watches
        .create(
            &s.st,
            &Owner::named(Kind::Proxy, "pam"),
            new_watch(&s, G, "urn:a"),
            Utc::now(),
        )
        .unwrap();
    s.update("alice", "main", &label("urn:a", "A")).await;
    s.follow().await;
    let b = s.st.watches.batches.waiting().pop().unwrap();
    assert!(build(&s, &b, Utc::now()).is_ok());
    let dir = s.st.data_dir.clone();
    let mode = |m| std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(m)).unwrap();
    mode(0o500);
    s.proxied("/$/ping", "pam", "others", Some("pam@example.org"))
        .await;
    let e = build(&s, &b, Utc::now());
    mode(0o700);
    assert!(e.is_err(), "mailed under groups that were taken away");
    let file = || std::fs::read_to_string(s.st.data_dir.join(FILE)).unwrap();
    assert!(!file().contains("others"));
    s.proxied("/$/ping", "pam", "others", Some("pam@example.org"))
        .await;
    assert!(
        file().contains("others"),
        "the revocation was not saved again"
    );
}

/// Review finding email-ui-r2 1: words that could not be recorded outlast a full
/// memory of vouchings.
#[cfg(unix)]
#[tokio::test]
async fn an_unrecorded_revocation_outlasts_a_full_memory() {
    use std::os::unix::fs::PermissionsExt;
    let mut s = server();
    mailing(&s, 9).await;
    s.proxied("/$/ping", "pam", "staff", Some("pam@example.org"))
        .await;
    s.st.watches
        .create(
            &s.st,
            &Owner::named(Kind::Proxy, "pam"),
            new_watch(&s, G, "urn:a"),
            Utc::now(),
        )
        .unwrap();
    s.update("alice", "main", &label("urn:a", "A")).await;
    s.follow().await;
    let b = s.st.watches.batches.waiting().pop().unwrap();
    let dir = s.st.data_dir.clone();
    let mode = |m| std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(m)).unwrap();
    mode(0o500);
    s.proxied("/$/ping", "pam", "others", Some("pam@example.org"))
        .await;
    {
        // owners whose words could not be recorded either fill the memory
        let mut m = s.st.watches.test_vouched().lock();
        for i in m.len()..VOUCHED_MAX {
            let owner = Owner::named(Kind::Proxy, &format!("p{i}"));
            m.insert(
                owner.key(),
                Vouch {
                    owner,
                    written: None,
                    pending: true,
                },
            );
        }
    }
    s.proxied("/$/ping", "quinn", "staff", None).await;
    let e = build(&s, &b, Utc::now());
    mode(0o700);
    assert!(e.is_err(), "mailed under groups that were taken away");
    s.update("alice", "main", &label("urn:a", "A2")).await;
    s.follow().await;
    let (ws, _, _) = s.st.watches.snapshot(&s.st).unwrap();
    let w = ws.iter().find(|x| x.owner.name == "pam").unwrap();
    assert_eq!(
        w.matches.len(),
        1,
        "a match under groups that were taken away"
    );
    s.proxied("/$/ping", "pam", "others", Some("pam@example.org"))
        .await;
    let file = std::fs::read_to_string(s.st.data_dir.join(FILE)).unwrap();
    assert!(file.contains("others"), "the revocation was not recorded");
}

/// Review findings email-ui-r2 3 and email-ui-r3 2: retrying a record that failed
/// does not make the follower authorize again, the record that succeeds does, and a
/// forgotten word then leaves the follower with the recorded groups.
#[cfg(unix)]
#[tokio::test]
async fn a_retried_record_reaches_the_follower_once() {
    use std::os::unix::fs::PermissionsExt;
    let mut s = server();
    s.proxied("/$/ping", "pam", "staff", Some("pam@example.org"))
        .await;
    let (w, _) =
        s.st.watches
            .create(
                &s.st,
                &Owner::named(Kind::Proxy, "pam"),
                new_watch(&s, G, "urn:a"),
                Utc::now(),
            )
            .unwrap();
    s.update("alice", "main", &label("urn:a", "A")).await;
    s.follow().await;
    let dir = s.st.data_dir.clone();
    let mode = |m| std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(m)).unwrap();
    let path = s.st.data_dir.join(FILE);
    let file = || std::fs::read_to_string(&path).unwrap();
    mode(0o500);
    let v0 = s.st.watches.version();
    s.proxied("/$/ping", "pam", "others", Some("pam@example.org"))
        .await;
    let v1 = s.st.watches.version();
    assert!(v1 > v0, "the follower did not hear of new groups");
    s.proxied("/$/ping", "pam", "others", Some("pam@example.org"))
        .await;
    assert_eq!(
        s.st.watches.version(),
        v1,
        "a failed retry woke the follower"
    );
    assert!(!file().contains("others"));
    s.follow().await;
    mode(0o700);
    s.proxied("/$/ping", "pam", "others", Some("pam@example.org"))
        .await;
    assert!(file().contains("others"), "the record was not retried");
    let v2 = s.st.watches.version();
    assert!(v2 > v1, "the follower kept the groups recorded before");
    s.proxied("/$/ping", "pam", "others", Some("pam@example.org"))
        .await;
    assert_eq!(
        s.st.watches.version(),
        v2,
        "a recorded word woke the follower"
    );
    // the word is forgotten, as a full memory forgets recorded words
    s.st.watches
        .test_vouched()
        .lock()
        .remove(&Owner::named(Kind::Proxy, "pam").key());
    s.update("alice", "main", &label("urn:a", "A2")).await;
    s.follow().await;
    let (ws, _, _) = s.st.watches.snapshot(&s.st).unwrap();
    let w = ws.iter().find(|x| x.id == w.id).unwrap();
    assert_eq!(
        w.matches.len(),
        1,
        "a match under groups that were taken away"
    );
}

/// Review finding email-ui-r3 3: the memory keeps unrecorded words only for owners of
/// watches, so neither a refused file nor owners who removed their watches grow it.
#[cfg(unix)]
#[tokio::test]
async fn unrecorded_words_are_kept_only_for_owners_of_watches() {
    use std::os::unix::fs::PermissionsExt;
    let s = server();
    s.proxied("/$/ping", "pam", "staff", Some("pam@example.org"))
        .await;
    let (w, _) =
        s.st.watches
            .create(
                &s.st,
                &Owner::named(Kind::Proxy, "pam"),
                new_watch(&s, G, "urn:a"),
                Utc::now(),
            )
            .unwrap();
    let dir = s.st.data_dir.clone();
    let mode = |m| std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(m)).unwrap();
    mode(0o500);
    s.proxied("/$/ping", "pam", "others", Some("pam@example.org"))
        .await;
    mode(0o700);
    let pam = Owner::named(Kind::Proxy, "pam").key();
    assert!(s.st.watches.test_vouched().lock()[&pam].pending);
    // pam's last watch goes, and the memory fills
    s.st.watches.remove_where(&s.st, |x| x.id == w.id);
    let who = |n: usize| Identity {
        kind: Kind::Proxy,
        name: format!("p{n}"),
        groups: vec!["staff".into()],
        display_name: None,
    };
    for n in 0..VOUCHED_MAX + 10 {
        s.st.watches
            .vouched(&s.st, &who(n), true, &EmailClaim::Unknown, Utc::now());
    }
    let m = s.st.watches.test_vouched().lock();
    assert!(
        !m.contains_key(&pam),
        "the word of an owner without watches was kept"
    );
    assert!(m.len() <= VOUCHED_MAX, "{}", m.len());
    drop(m);

    // a refused file: every word would be pending
    let r = server();
    std::fs::write(r.st.data_dir.join(FILE), r#"{"format": 99, "watches": []}"#).unwrap();
    for n in 0..VOUCHED_MAX + 10 {
        r.st.watches
            .vouched(&r.st, &who(n), true, &EmailClaim::Unknown, Utc::now());
    }
    let n = r.st.watches.test_vouched().lock().len();
    assert!(n <= VOUCHED_MAX, "{n}");
}

/// Review finding email-ui-r3 1: a restore in place swaps a dataset's store while it
/// is out of the catalog, and removes no watch meanwhile.
#[tokio::test]
async fn a_restore_in_place_removes_no_watch() {
    let mut s = server();
    let w = s
        .watch(
            "bob",
            json!({"dataset": "ds", "graph": G, "entity": "urn:a"}),
        )
        .await;
    let id = w["id"].as_str().unwrap().to_string();
    assert!(s.st.delete("ds").unwrap());
    let kept = |s: &Srv| {
        s.st.watches
            .snapshot(&s.st)
            .unwrap()
            .0
            .iter()
            .any(|x| x.id == id)
    };
    {
        let st = s.st.clone();
        let _swap = st.swapping();
        s.follow().await;
        assert!(kept(&s), "removed while a store was swapped");
    }
    let st = s.st.clone();
    let mut once = true;
    *s.st.watches.before_scan.lock() = Some(Box::new(move || {
        if std::mem::take(&mut once) {
            drop(st.swapping());
        }
    }));
    s.follow().await;
    assert!(kept(&s), "removed while a swap came and went");
    s.follow().await;
    *s.st.watches.before_scan.lock() = None;
    assert!(!kept(&s));
}

/// Review finding email-ui-r2 2: a deletion or rename that starts while the follower
/// reads the catalog removes no watch. The catalog's own window, where a dataset that
/// is renamed is in no list, cannot be paused from here, so the test starts and ends
/// a deletion inside the follower's reading instead.
#[tokio::test]
async fn a_rename_during_the_catalog_read_removes_no_watch() {
    let mut s = server();
    let w = s
        .watch(
            "bob",
            json!({"dataset": "ds", "graph": G, "entity": "urn:a"}),
        )
        .await;
    let id = w["id"].as_str().unwrap().to_string();
    assert!(s.st.delete("ds").unwrap());
    let st = s.st.clone();
    let mut once = true;
    *s.st.watches.before_scan.lock() = Some(Box::new(move || {
        if std::mem::take(&mut once) {
            drop(st.leave_for_tests("elsewhere"));
        }
    }));
    let kept = |s: &Srv| {
        s.st.watches
            .snapshot(&s.st)
            .unwrap()
            .0
            .iter()
            .any(|x| x.id == id)
    };
    s.follow().await;
    assert!(kept(&s), "removed while a rename moved a dataset");
    s.follow().await;
    *s.st.watches.before_scan.lock() = None;
    assert!(!kept(&s));
}

#[test]
fn routes_never_carry_watch_mail() {
    let check = |v: J| sparkles_runtime::notify::config::parse(&v).and_then(|c| c.validate());
    let ch = |to: J| json!({"type": "email", "host": "mail.example.org", "from": "s@example.org", "to": to, "watchers": true});
    assert!(check(json!({"channels": {"w": ch(json!([]))}})).is_ok());
    let e = check(json!({"channels": {"w": ch(json!([]))}, "routes": {"*": ["w"]}})).unwrap_err();
    assert!(e.contains("only carries watches"), "{e}");
    for key in ["entity.changed", "entity.*"] {
        let e =
            check(json!({"channels": {"w": ch(json!(["a@example.org"]))}, "routes": {key: ["w"]}}))
                .unwrap_err();
        assert!(e.contains("owners of watches"), "{e}");
    }
    let all = sparkles_runtime::notify::config::parse(&json!({
        "channels": {"w": ch(json!(["a@example.org"]))}, "routes": {"*": ["w"]}
    }))
    .unwrap();
    assert_eq!(all.route("backup.failed"), ["w"]);
    assert!(all.route("entity.changed").is_empty());
    let plain =
        json!({"type": "email", "host": "mail.example.org", "from": "s@example.org", "to": []});
    assert!(check(json!({"channels": {"p": plain}})).is_err());
}

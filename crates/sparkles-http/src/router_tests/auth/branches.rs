//! Grants limited to branches (F09 §6.1, A16): a grant with `branches` covers only those
//! branches, a branch it does not cover answers like one that does not exist, and a
//! grant limited to some graphs can neither create branches nor merge, and deletes only
//! the scratch branches it created.

use super::*;

fn users() -> String {
    format!(
        r#"
[[users]]
name = "owner"
password = "{owner}"
datasets = {{ br = "admin" }}

[[users]]
name = "devs"
password = "{devs}"
[[users.grants]]
dataset = "br"
level = "write"
branches = ["dev*"]

[[users]]
name = "graphy"
password = "{graphy}"
[[users.grants]]
dataset = "br"
level = "write"
graphs = ["http://ex/g"]
"#,
        owner = user_pw("owner"),
        devs = user_pw("devs"),
        graphy = user_pw("graphy"),
    )
}

fn br_server(extra_users: &str) -> AuthServer {
    let extra = if extra_users.is_empty() {
        users()
    } else {
        format!("{}\n{extra_users}", users())
    };
    let s = build_extra(extra);
    s.state.attach("br", DbType::Persistent, None).unwrap();
    s
}

async fn create_branches(app: &Router, names: &[&str]) {
    for name in names {
        let r = post_json_user(
            app,
            "owner",
            "/api/v1/datasets/br/branches",
            &format!(r#"{{"name":"{name}"}}"#),
        )
        .await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    }
}

async fn post_json(app: &Router, user: &str, uri: &str, body: &str) -> R {
    post_json_user(app, user, uri, body).await
}

async fn patch_json(app: &Router, user: &str, uri: &str, body: &str) -> R {
    patch_json_user(app, user, uri, body).await
}

async fn put_json(app: &Router, user: &str, uri: &str, body: &str) -> R {
    put_json_user(app, user, uri, body).await
}

const GATE_SUITE: &str = "urn:example:release";
const GATE_CHECK: &str = "urn:example:release#no-bad";

async fn install_gate_suite(app: &Router) {
    let r = update_as(
        app,
        "br",
        &b("owner"),
        &format!(
            "PREFIX chk: <urn:x-sparkles:checks#>
             INSERT DATA {{ <urn:a> <urn:p> <urn:o> .
               GRAPH <{GATE_SUITE}> {{
                 <{GATE_SUITE}> a chk:Suite ; chk:check <{GATE_CHECK}> .
                 <{GATE_CHECK}> a chk:QueryCheck ; chk:query \"SELECT ?s WHERE {{ ?s a <urn:Bad> }}\" .
               }} }}"
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
}

async fn gated_branch_server(extra_users: &str) -> AuthServer {
    let s = br_server(extra_users);
    install_gate_suite(&s.app).await;
    let r = patch_json(
        &s.app,
        "owner",
        "/api/v1/datasets/br/branches/main",
        r#"{"protected":true}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    let r = put_json(
        &s.app,
        "owner",
        "/api/v1/datasets/br/branches/main/gate",
        &format!(r#"{{"suites":["{GATE_SUITE}"]}}"#),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    create_branches(&s.app, &["dev"]).await;
    s
}

/// C18 A30: the agent template lets an agent write its own graphs on main, change a
/// curated graph only on its proposal branches, and never merge.
#[tokio::test]
async fn c18_a30_agent_template() {
    let template = sparkles_runtime::auth::cli::agent_template(
        "agent-7",
        "org",
        "https://example.org/memory/agents/agent-7/",
        &[
            "https://example.org/hr".into(),
            "https://example.org/memory/consolidated".into(),
        ],
        Some("https://example.org/memory/import/"),
    )
    .unwrap();
    let s = build_extra(format!(
        "{template}\n[[users]]\nname = \"agent-7\"\npassword = \"{a}\"\nroles = [\"agent-7\"]\n\n[[users]]\nname = \"owner\"\npassword = \"{o}\"\ndatasets = {{ org = \"admin\" }}\n",
        a = user_pw("agent-7"),
        o = user_pw("owner"),
    ));
    s.state.attach("org", DbType::Persistent, None).unwrap();
    let app = &s.app;
    let r = post_json(
        app,
        "owner",
        "/api/v1/datasets/org/branches",
        r#"{"name":"proposals.agent-7.fix"}"#,
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::CREATED,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    let agent = b("agent-7");
    let write = |g: &str| format!("INSERT DATA {{ GRAPH <{g}> {{ <a:x> <a:y> <a:z> }} }}");
    // its own graphs on main
    let r = update_as(
        app,
        "org",
        &agent,
        &write("https://example.org/memory/agents/agent-7/sessions/s1"),
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    // with --import, its import graphs on main (C18 §8.10.2), and no one else's
    let r = update_as(
        app,
        "org",
        &agent,
        &write("https://example.org/memory/import/agent-7/claude-code/local.x.1/memory/m"),
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    let r = update_as(
        app,
        "org",
        &agent,
        &write("https://example.org/memory/import/ana/claude-code/local.x.1/memory/m"),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    // a curated graph: not on main, but on its proposal branch
    let r = update_as(app, "org", &agent, &write("https://example.org/hr")).await;
    assert_eq!(
        r.status,
        StatusCode::FORBIDDEN,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    let r = update_as(
        app,
        "org@proposals.agent-7.fix",
        &agent,
        &write("https://example.org/hr"),
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    // never a merge or a merge preview
    let r = post_json(
        app,
        "agent-7",
        "/api/v1/datasets/org/merge",
        r#"{"source":"proposals.agent-7.fix"}"#,
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::FORBIDDEN,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    let r = post_json(
        app,
        "agent-7",
        "/api/v1/datasets/org/merge",
        r#"{"source":"proposals.agent-7.fix","dryRun":true}"#,
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::FORBIDDEN,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    // it reads everything
    let r = get_as(app, &format!("/org{ASK}"), Some(&agent)).await;
    assert_eq!(r.status, StatusCode::OK);
    // bad input
    assert!(
        sparkles_runtime::auth::cli::agent_template(
            "bad name",
            "org",
            "https://x.example/",
            &[],
            None
        )
        .is_err()
    );
    assert!(
        sparkles_runtime::auth::cli::agent_template(
            "a",
            "org",
            "https://x.example/a/",
            &["https://x.example/*".into()],
            None
        )
        .is_err()
    );
    assert!(
        sparkles_runtime::auth::cli::agent_template(
            "a",
            "org",
            "https://x.example/a/",
            &[],
            Some("no iri")
        )
        .is_err()
    );
}

#[tokio::test]
async fn reviewed_apply_checks_grants_even_with_the_exact_branch_tag() {
    let s = br_server("");
    create_branches(&s.app, &["dev", "other"]).await;
    let main = s.state.get("br").unwrap();
    let owner = main.store.dataset_id();
    for branch in ["other", "dev"] {
        let ds = s.state.branch_dataset(&main, branch).unwrap();
        let id = ds.store.branch_id();
        assert_eq!(ds.store.head_commit().seq, 0);
        let r = call(
            &s.app,
            "POST",
            &format!("/br@{branch}/update?receipt=true"),
            &[
                ("authorization", &b("devs")),
                ("content-type", "application/vnd.sparkles.update-apply+json"),
                ("if-match", &format!("W/\"{id}:0:ttl\"")),
            ],
            &serde_json::json!({"datasetId": owner, "applyUpdate": INSERT}).to_string(),
        )
        .await;
        if branch == "other" {
            assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
            assert_eq!(r.json()["code"], "no-such-branch");
            assert_eq!(ds.store.head_commit().seq, 0);
        } else {
            assert_eq!(r.status, StatusCode::OK, "{}", r.text());
            assert_eq!(r.json()["commit"]["parent"], 0);
            assert_eq!(ds.store.head_commit().seq, 1);
        }
    }
    assert_eq!(main.store.head_commit().seq, 0);
}

#[tokio::test]
async fn a16_grants_limited_to_branches() {
    let s = br_server("");
    let app = &s.app;
    // the owner makes dev and other
    create_branches(app, &["dev", "other"]).await;
    let devs = b("devs");
    // devs writes dev
    let r = update_as(app, "br@dev", &devs, INSERT).await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    let r = call(
        app,
        "POST",
        "/br/update?branch=dev",
        &[
            ("authorization", &devs),
            ("content-type", "application/sparql-update"),
        ],
        "INSERT DATA { <a:x> <a:y> <a:z> }",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    // creates dev2 from dev
    let r = post_json(
        app,
        "devs",
        "/api/v1/datasets/br/branches",
        r#"{"name":"dev2","from":"dev"}"#,
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::CREATED,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    // other answers as a branch that does not exist
    let r = get_as(app, &format!("/br{ASK}&branch=other"), Some(&devs)).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert_eq!(r.json()["code"], "no-such-branch");
    let r = get_as(app, &format!("/br{ASK}&branch=nope"), Some(&devs)).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert_eq!(r.json()["code"], "no-such-branch");
    // main is known to exist: a write there is forbidden
    let r = update_as(app, "br", &devs, INSERT).await;
    assert_eq!(
        r.status,
        StatusCode::FORBIDDEN,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    // the listing shows only the covered branches
    let r = get_as(app, "/api/v1/datasets/br/branches", Some(&devs)).await;
    assert_eq!(r.status, StatusCode::OK);
    let names: Vec<String> = r.json()["branches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["name"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(names, ["dev", "dev2"]);
    // so does the commit graph, which draws only those branches
    let r = get_as(app, "/api/v1/datasets/br/commit-graph", Some(&devs)).await;
    assert_eq!(r.status, StatusCode::OK);
    let g = r.json();
    let drawn: Vec<&str> = g["branches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["name"].as_str().unwrap())
        .collect();
    assert_eq!(drawn, ["dev", "dev2"]);
    assert!(
        g["commits"]
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c["branch"] == "dev" || c["branch"] == "dev2"),
        "{g}"
    );
    let r = get_as(
        app,
        "/api/v1/datasets/br/commit-graph?branches=other",
        Some(&devs),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let r = get_as(
        app,
        "/api/v1/datasets/br/commit-graph?branches=main",
        Some(&devs),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    // a merge into main needs write on main
    let r = post_json(
        app,
        "devs",
        "/api/v1/datasets/br/merge",
        r#"{"source":"dev"}"#,
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::FORBIDDEN,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    // but dev2 into dev is fine
    let r = post_json(
        app,
        "devs",
        "/api/v1/datasets/br/merge",
        r#"{"source":"dev2","target":"dev"}"#,
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    // protecting needs admin on the branch
    let r = call(
        app,
        "PATCH",
        "/api/v1/datasets/br/branches/dev",
        &[
            ("authorization", &devs),
            ("content-type", "application/json"),
        ],
        r#"{"protected":true}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);

    // a grant limited to some graphs can neither create branches nor merge
    let r = post_json(
        app,
        "graphy",
        "/api/v1/datasets/br/branches",
        r#"{"name":"g1"}"#,
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::FORBIDDEN,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    let r = post_json(
        app,
        "graphy",
        "/api/v1/datasets/br/merge",
        r#"{"source":"dev"}"#,
    )
    .await;
    assert!(
        matches!(r.status, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
        "{}",
        r.status
    );

    // nor delete a branch, except a scratch branch it created (C17 §5.7)
    let graphy = b("graphy");
    let r = call(
        app,
        "DELETE",
        "/api/v1/datasets/br/branches/other",
        &[("authorization", &graphy)],
        "",
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::FORBIDDEN,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    let ds = s.state.datasets().get("br").cloned().unwrap();
    ds.store
        .set_branch_scratch(
            "other",
            Some(sparkles::branch::Scratch {
                creator: "user:devs".into(),
                keep: false,
                shared_with: Vec::new(),
                review_queue: None,
            }),
        )
        .unwrap();
    let r = call(
        app,
        "DELETE",
        "/api/v1/datasets/br/branches/other",
        &[("authorization", &graphy)],
        "",
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "another's scratch branch");
    ds.store
        .set_branch_scratch(
            "other",
            Some(sparkles::branch::Scratch {
                creator: "user:graphy".into(),
                keep: false,
                shared_with: Vec::new(),
                review_queue: None,
            }),
        )
        .unwrap();
    let r = call(
        app,
        "DELETE",
        "/api/v1/datasets/br/branches/other",
        &[("authorization", &graphy)],
        "",
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::NO_CONTENT,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
}

/// Relinking needs admin on the branch: write is not enough, and a grant limited to
/// some branches may relink those it covers but no other.
#[tokio::test]
async fn relinking_needs_admin_on_the_branch() {
    let s = br_server(&format!(
        r#"
[[users]]
name = "keeper"
password = "{}"
[[users.grants]]
dataset = "br"
level = "admin"
branches = ["dev*"]
"#,
        user_pw("keeper"),
    ));
    let app = &s.app;
    create_branches(app, &["dev", "other"]).await;
    let r = post_json(app, "devs", "/api/v1/datasets/br/branches/dev/relink", "").await;
    assert_eq!(
        r.status,
        StatusCode::FORBIDDEN,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    let r = post_json(
        app,
        "keeper",
        "/api/v1/datasets/br/branches/other/relink",
        "",
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert_eq!(r.json()["code"], "no-such-branch");
    let r = post_json(app, "graphy", "/api/v1/datasets/br/branches/dev/relink", "").await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    for (user, branch) in [("keeper", "dev"), ("owner", "other")] {
        let r = post_json(
            app,
            user,
            &format!("/api/v1/datasets/br/branches/{branch}/relink"),
            "",
        )
        .await;
        assert_eq!(
            r.status,
            StatusCode::OK,
            "{user} {branch}: {}",
            String::from_utf8_lossy(&r.body)
        );
        assert_eq!(r.json()["branch"], branch);
    }
}

#[tokio::test]
async fn a28_renames_reverts_and_cherry_picks_follow_branch_grants() {
    let s = br_server("");
    let app = &s.app;
    create_branches(app, &["dev", "dev2"]).await;
    let devs = b("devs");
    let r = update_as(app, "br@dev", &devs, INSERT).await;
    assert_eq!(r.status, StatusCode::OK);
    // devs may revert and cherry-pick on its branches, not on main
    let r = post_json(
        app,
        "devs",
        "/api/v1/datasets/br/revert?branch=dev&commit=1",
        "",
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    let r = post_json(app, "devs", "/api/v1/datasets/br/revert?commit=1", "").await;
    assert_eq!(
        r.status,
        StatusCode::FORBIDDEN,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    let r = post_json(
        app,
        "devs",
        "/api/v1/datasets/br/cherry-pick?source=dev&commit=1&branch=dev2",
        "",
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    let r = post_json(
        app,
        "devs",
        "/api/v1/datasets/br/cherry-pick?source=dev&commit=1",
        "",
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::FORBIDDEN,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    // devs may rename within its grant, and no grant changes what it covers
    let r = patch_json(
        app,
        "devs",
        "/api/v1/datasets/br/branches/dev2",
        r#"{"name":"dev3"}"#,
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    assert_eq!(r.json()["name"], "dev3");
    assert_eq!(r.json()["grantsChanged"], 0);
    // not out of it
    let r = patch_json(
        app,
        "devs",
        "/api/v1/datasets/br/branches/dev3",
        r#"{"name":"other"}"#,
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::FORBIDDEN,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    // the owner may, and is told that devs' grant no longer covers the branch
    let r = patch_json(
        app,
        "owner",
        "/api/v1/datasets/br/branches/dev",
        r#"{"name":"feature"}"#,
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    assert_eq!(r.json()["grantsChanged"], 1);
    let r = update_as(app, "br@feature", &devs, INSERT).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

/// The branch listing, each branch's description and the head of `br`, without the
/// sizes of the branches' files, which change as they are opened.
async fn branch_state(app: &Router, st: &AppState, auth: &str) -> (Vec<J>, u64) {
    fn without_sizes(mut b: J) -> J {
        b.as_object_mut().unwrap().remove("storage");
        b
    }
    let r = get_as(app, "/api/v1/datasets/br/branches", Some(auth)).await;
    assert_eq!(r.status, StatusCode::OK);
    let mut list = r.json();
    let all: Vec<J> = list["branches"]
        .as_array()
        .unwrap()
        .iter()
        .cloned()
        .map(without_sizes)
        .collect();
    list["branches"] = J::Array(all);
    let mut infos = vec![list];
    for name in ["main", "dev", "dev2"] {
        let r = get_as(
            app,
            &format!("/api/v1/datasets/br/branches/{name}"),
            Some(auth),
        )
        .await;
        assert_eq!(r.status, StatusCode::OK, "{name}");
        infos.push(without_sizes(r.json()));
    }
    (infos, head(st, "br"))
}

/// A read-only server refuses every branch mutation as it refuses an update, whoever
/// asks, and changes no branch, head or setting.
#[tokio::test]
async fn read_only_servers_refuse_branch_mutations() {
    let mut s = br_server("");
    create_branches(&s.app, &["dev", "dev2"]).await;
    let r = update_as(&s.app, "br@dev", &b("owner"), INSERT).await;
    assert_eq!(r.status, StatusCode::OK);
    s.fixture.read_only = true;
    let s = s.restart();
    // reopened from its directory
    if s.state.get("br").is_none() {
        s.state.attach("br", DbType::Persistent, None).unwrap();
    }
    let app = &s.app;
    assert!(s.state.read_only);
    let owner = b("owner");
    let before = branch_state(app, &s.state, &owner).await;
    // the update endpoint's answer, which every branch mutation gives
    let r = update_as(app, "br", &owner, INSERT).await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    // without the request's own id
    let shape = |mut v: J| {
        v.as_object_mut().unwrap().remove("requestId");
        v
    };
    let refusal = shape(r.json());
    assert_eq!(refusal["error"], "server is read-only");
    let json = |user: &str| {
        vec![
            ("authorization".to_string(), b(user)),
            ("content-type".to_string(), "application/json".to_string()),
        ]
    };
    let mut async_merge = json("owner");
    async_merge.push(("prefer".into(), "respond-async".into()));
    // method, path, headers, body
    type Case<'a> = (&'a str, &'a str, Vec<(String, String)>, &'a str);
    let cases: Vec<Case> = vec![
        (
            "POST",
            "/api/v1/datasets/br/branches",
            json("owner"),
            r#"{"name":"dev3"}"#,
        ),
        (
            "POST",
            "/api/v1/datasets/br/branches",
            json("devs"),
            r#"{"name":"dev4","from":"dev"}"#,
        ),
        (
            "PATCH",
            "/api/v1/datasets/br/branches",
            json("owner"),
            r#"{"exemptPredicates":["urn:p"]}"#,
        ),
        (
            "PATCH",
            "/api/v1/datasets/br/branches/dev",
            json("devs"),
            r#"{"note":"changed"}"#,
        ),
        (
            "PATCH",
            "/api/v1/datasets/br/branches/dev",
            json("owner"),
            r#"{"protected":true}"#,
        ),
        (
            "PATCH",
            "/api/v1/datasets/br/branches/dev2",
            json("devs"),
            r#"{"name":"dev5"}"#,
        ),
        (
            "DELETE",
            "/api/v1/datasets/br/branches/dev2",
            json("devs"),
            "",
        ),
        (
            "DELETE",
            "/api/v1/datasets/br/branches/dev?reparent=true",
            json("devs"),
            "",
        ),
        (
            "DELETE",
            "/api/v1/datasets/br/branches/dev?force=true",
            json("owner"),
            "",
        ),
        (
            "POST",
            "/api/v1/datasets/br/merge",
            json("owner"),
            r#"{"source":"dev"}"#,
        ),
        (
            "POST",
            "/api/v1/datasets/br/merge",
            async_merge,
            r#"{"source":"dev"}"#,
        ),
        (
            "POST",
            "/api/v1/datasets/br/merge",
            json("devs"),
            r#"{"source":"dev","target":"dev2"}"#,
        ),
        (
            "POST",
            "/api/v1/datasets/br/merge",
            json("owner"),
            r#"{"source":"dev","squash":true}"#,
        ),
        (
            "POST",
            "/api/v1/datasets/br/merge",
            json("owner"),
            r#"{"source":"dev","ff":"replay"}"#,
        ),
        (
            "POST",
            "/api/v1/datasets/br/merge",
            json("owner"),
            r#"{"source":"dev","dryRun":true}"#,
        ),
        (
            "POST",
            "/api/v1/datasets/br/revert?branch=dev&commit=1",
            json("devs"),
            "",
        ),
        (
            "POST",
            "/api/v1/datasets/br/cherry-pick?source=dev&commit=1&branch=dev2",
            json("devs"),
            "",
        ),
        (
            "POST",
            "/api/v1/datasets/br/branches/dev/relink",
            json("owner"),
            "",
        ),
    ];
    for (method, uri, headers, body) in &cases {
        let h: Vec<(&str, &str)> = headers
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let r = call(app, method, uri, &h, body).await;
        assert_eq!(
            r.status,
            StatusCode::CONFLICT,
            "{method} {uri} {body}: {}",
            String::from_utf8_lossy(&r.body)
        );
        assert_eq!(shape(r.json()), refusal, "{method} {uri} {body}");
    }
    assert_eq!(branch_state(app, &s.state, &owner).await, before);
    // Previews require an explicit opt-in on read-only servers.
    let r = post_json(
        app,
        "owner",
        "/api/v1/datasets/br/merge",
        r#"{"source":"dev","dryRun":true}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.text());
}

#[tokio::test]
async fn authoring_consult_hidden_branch_uuid_is_not_an_oracle() {
    let s = br_server(&format!(
        "[[users]]\nname = \"info-only\"\npassword = \"{}\"\n[[users.grants]]\ndataset = \"br\"\nlevel = \"read\"\nendpoints = [\"info\"]\n",
        user_pw("info-only"),
    ));
    create_branches(&s.app, &["dev", "hidden"]).await;
    let mut failures = Vec::new();
    for method in ["GET", "POST"] {
        for path_form in [true, false] {
            let mut denied = Vec::new();
            for name in ["hidden", "missing"] {
                let query = "query=ASK%7B%7D";
                let uri = if path_form {
                    format!("/br@{name}/sparql?{query}")
                } else {
                    format!("/br/sparql?branch={name}&{query}")
                };
                let r = call(
                    &s.app,
                    method,
                    &uri,
                    &[
                        ("authorization", &b("devs")),
                        ("content-type", "application/sparql-query"),
                    ],
                    if method == "POST" { "ASK {}" } else { "" },
                )
                .await;
                if r.status != StatusCode::NOT_FOUND
                    || !r.header("sparkles-branch-id").is_empty()
                    || !r.header("sparkles-branch").is_empty()
                {
                    failures.push(format!(
                        "{method} {uri}: {} headers={:?} body={}",
                        r.status,
                        r.headers,
                        r.text()
                    ));
                }
                let mut normalized = r.err();
                normalized["error"] = J::String(
                    normalized["error"]
                        .as_str()
                        .unwrap()
                        .replace(name, "<requested>"),
                );
                denied.push(normalized);
            }
            assert_eq!(
                denied[0], denied[1],
                "hidden and absent refusal bodies differ"
            );
        }
    }
    let unauth = get_as(&s.app, "/br@hidden/sparql?query=ASK%7B%7D", None).await;
    if unauth.status != StatusCode::UNAUTHORIZED || !unauth.header("sparkles-branch-id").is_empty()
    {
        failures.push(format!(
            "unauthenticated response: {} {:?}",
            unauth.status, unauth.headers
        ));
    }
    let endpoint_denied = get_as(
        &s.app,
        "/br@hidden/sparql?query=ASK%7B%7D",
        Some(&b("info-only")),
    )
    .await;
    if endpoint_denied.status != StatusCode::FORBIDDEN
        || !endpoint_denied.header("sparkles-branch-id").is_empty()
    {
        failures.push(format!(
            "endpoint denial: {} {:?}",
            endpoint_denied.status, endpoint_denied.headers
        ));
    }
    let allowed = get_as(&s.app, "/br@dev/sparql?query=ASK%7B%7D", Some(&b("devs"))).await;
    assert_eq!(allowed.status, StatusCode::OK, "{}", allowed.text());
    assert_eq!(
        allowed.header("sparkles-branch-id"),
        s.state
            .get("br")
            .unwrap()
            .store
            .branch_id_of("dev")
            .unwrap()
            .to_string()
    );
    assert!(
        failures.is_empty(),
        "identity oracle responses: {failures:#?}"
    );
}

#[tokio::test]
async fn index_settings_require_whole_dataset_admin() {
    use axum::{Extension, middleware};
    use sparkles_runtime::auth::{Access, Grants, Kind, Level, Principal, Restricted, Scheme};

    let s = build(Fixture::default());
    let ds = s.state.attach("br", DbType::Persistent, None).unwrap();
    ds.dataset
        .create_branch("work", &Default::default())
        .unwrap();
    let router = |grants: Grants, branch| {
        // A graph-limited admin is an effective principal the TOML grant syntax
        // refuses to construct. Inject it at the boundary checked by the handler.
        let p =
            Principal::new(Kind::User, "test", Scheme::Basic, Access::of(grants)).on_branch(branch);
        sparkles_runtime::settings::http::routes()
            .with_state(s.state.clone())
            .layer(Extension(p))
            .layer(middleware::from_fn_with_state(
                s.state.clone(),
                crate::branches::select,
            ))
    };
    let headers = [("content-type", "application/json")];
    for (branches, graphs) in [
        (Some(vec!["work".into()]), None),
        (None, Some(vec!["http://example.org/allowed".into()])),
    ] {
        let grants = Grants {
            restricted: vec![Restricted {
                dataset: "br".into(),
                level: Level::Admin,
                branches,
                graphs,
                endpoints: None,
                lifts: vec![],
                server_models: false,
                views: Default::default(),
            }],
            ..Default::default()
        };
        for branch in [None, Some("work")] {
            let app = router(grants.clone(), branch);
            let uri = if branch.is_some() {
                "/api/v1/datasets/br/settings/index?branch=work"
            } else {
                "/api/v1/datasets/br/settings/index"
            };
            if branch.is_some() {
                let r = call(&app, "GET", uri, &headers, "").await;
                assert_eq!(r.status, StatusCode::OK, "{}", r.text());
            }
            for method in ["PUT", "PATCH", "DELETE"] {
                let body = if method == "DELETE" {
                    ""
                } else {
                    r#"{"patterns":false}"#
                };
                let r = call(&app, method, uri, &headers, body).await;
                assert_eq!(
                    r.status,
                    StatusCode::FORBIDDEN,
                    "{method} {uri}: {}",
                    r.text()
                );
                assert!(r.text().contains("admin on the whole dataset"));
            }
        }
    }
    let app = router(
        Grants {
            datasets: vec![("br".into(), Level::Admin)],
            ..Default::default()
        },
        Some("work"),
    );
    let r = call(
        &app,
        "PATCH",
        "/api/v1/datasets/br/settings/index?branch=work",
        &headers,
        r#"{"patterns":false}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["effective"]["patterns"], false);
}

/// Item 52: the settings history names authors and covers every kind, so a reader and an
/// administrator of some branches or graphs are refused.
#[tokio::test]
async fn settings_history_requires_whole_dataset_admin() {
    use axum::Extension;
    use sparkles_runtime::auth::{Access, Grants, Kind, Level, Principal, Restricted, Scheme};

    let s = build(Fixture::default());
    s.state.attach("br", DbType::Persistent, None).unwrap();
    let app = |grants: Grants| {
        let p = Principal::new(Kind::User, "test", Scheme::Basic, Access::of(grants));
        sparkles_runtime::settings::http::routes()
            .with_state(s.state.clone())
            .layer(Extension(p))
    };
    let on = |level| Grants {
        datasets: vec![("br".into(), level)],
        ..Default::default()
    };
    let limited = |branches, graphs| Grants {
        restricted: vec![Restricted {
            dataset: "br".into(),
            level: Level::Admin,
            branches,
            graphs,
            endpoints: None,
            lifts: vec![],
            server_models: false,
            views: Default::default(),
        }],
        ..Default::default()
    };
    let headers = [("content-type", "application/json")];
    let admin = app(on(Level::Admin));
    let r = call(
        &admin,
        "PATCH",
        "/api/v1/datasets/br/settings/assistant",
        &headers,
        r#"{"historyDays":3}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = call(
        &admin,
        "GET",
        "/api/v1/datasets/br/settings/history",
        &[],
        "",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["entries"][0]["author"], "user:test");
    for grants in [
        on(Level::Read),
        on(Level::Write),
        limited(Some(vec!["work".into()]), None),
        limited(None, Some(vec!["http://example.org/allowed".into()])),
    ] {
        let r = call(
            &app(grants),
            "GET",
            "/api/v1/datasets/br/settings/history",
            &[],
            "",
        )
        .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    }
}

/// C31 (item 1136): a protected branch that requires a gate suite refuses a failing
/// merge with each failed check, only an administrator requires suites or overrides the
/// gate, the override is bound to both heads, and the run record keeps who overrode.
#[tokio::test]
async fn required_gate_suites_refuse_failing_merges_and_overrides_need_admin() {
    const SUITE: &str = GATE_SUITE;
    const CHECK: &str = GATE_CHECK;
    let s = br_server(&format!(
        r#"
[[users]]
name = "writer"
password = "{}"
datasets = {{ br = "write" }}
"#,
        user_pw("writer"),
    ));
    let app = &s.app;
    let owner = b("owner");
    install_gate_suite(app).await;
    let suites = format!(r#"{{"suites":["{SUITE}"]}}"#);
    // requiring suites needs a protected branch, and admin
    let r = put_json(
        app,
        "owner",
        "/api/v1/datasets/br/branches/main/gate",
        &suites,
    )
    .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert_eq!(r.json()["code"], "branch-not-protected");
    let r = patch_json(
        app,
        "owner",
        "/api/v1/datasets/br/branches/main",
        r#"{"protected":true}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    let r = put_json(
        app,
        "writer",
        "/api/v1/datasets/br/branches/main/gate",
        &suites,
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = put_json(
        app,
        "owner",
        "/api/v1/datasets/br/branches/main/gate",
        &suites,
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    assert_eq!(r.json()["suites"][0]["state"], "current");
    let r = get_as(
        app,
        "/api/v1/datasets/br/branches/main/gate",
        Some(&b("writer")),
    )
    .await;
    assert_eq!(r.json()["suites"][0]["suite"], SUITE);
    // a failing merge
    let r = post_json(
        app,
        "owner",
        "/api/v1/datasets/br/branches",
        r#"{"name":"dev"}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED);
    let r = update_as(app, "br@dev", &owner, "INSERT DATA { <urn:x> a <urn:Bad> }").await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    let r = post_json(
        app,
        "writer",
        "/api/v1/datasets/br/merge",
        r#"{"source":"dev"}"#,
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    assert_eq!(r.json()["code"], "gate-failed");
    assert_eq!(r.json()["gate"]["suites"][0]["blocked"][0], CHECK);
    assert_eq!(
        r.json()["gate"]["suites"][0]["report"]["results"][0]["status"],
        "failed"
    );
    // a dry run meets the gate as the merge would
    let r = post_json(
        app,
        "writer",
        "/api/v1/datasets/br/merge",
        r#"{"source":"dev","dryRun":true}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(r.json()["code"], "gate-failed");
    // an override applies to merges only
    let r = post_json(
        app,
        "owner",
        "/api/v1/datasets/br/revert?branch=main&commit=1",
        r#"{"gateOverride":{"reason":"x","checks":[]}}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    // overrides: admin, bound to both heads
    let head = |name: &'static str| async move {
        get_as(
            app,
            &format!("/api/v1/datasets/br/branches/{name}"),
            Some(&b("owner")),
        )
        .await
        .json()["head"]
            .as_u64()
            .unwrap()
    };
    let (src, tgt) = (head("dev").await, head("main").await);
    // the refusal names both branches as the override must
    let refused = post_json(
        app,
        "owner",
        "/api/v1/datasets/br/merge",
        r#"{"source":"dev"}"#,
    )
    .await;
    let (sid, tid) = (
        refused.json()["gate"]["source"]["branchId"]
            .as_str()
            .unwrap()
            .to_string(),
        refused.json()["gate"]["target"]["branchId"]
            .as_str()
            .unwrap()
            .to_string(),
    );
    assert_eq!(refused.json()["gate"]["source"]["seq"], src);
    let bound = format!(
        r#"{{"source":"dev","expect":{{"source":{src},"target":{tgt},"sourceId":"{sid}","targetId":"{tid}"}},"gateOverride":{{"reason":"known exception","checks":["{CHECK}"]}}}}"#
    );
    let r = post_json(app, "writer", "/api/v1/datasets/br/merge", &bound).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let unbound = format!(
        r#"{{"source":"dev","gateOverride":{{"reason":"known exception","checks":["{CHECK}"]}}}}"#
    );
    let r = post_json(app, "owner", "/api/v1/datasets/br/merge", &unbound).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(r.json()["code"], "invalid-merge");
    let r = post_json(app, "owner", "/api/v1/datasets/br/merge", &bound).await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    assert_eq!(r.json()["gate"]["passed"], false);
    assert_eq!(r.json()["gate"]["overridden"]["principal"], "user:owner");
    // the run record
    let r = get_as(
        app,
        "/api/v1/datasets/br/branches/main/gate/runs",
        Some(&b("writer")),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    let runs = r.json()["runs"].clone();
    assert_eq!(runs.as_array().unwrap().len(), 1);
    assert_eq!(runs[0]["suite"], SUITE);
    assert_eq!(runs[0]["stale"], false);
    assert_eq!(runs[0]["overridden"]["reason"], "known exception");
    // a branch forked from main inherits main's records but lists none of its own
    let r = post_json(
        app,
        "owner",
        "/api/v1/datasets/br/branches",
        r#"{"name":"dev2"}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED);
    let r = get_as(
        app,
        "/api/v1/datasets/br/branches/dev2/gate/runs",
        Some(&b("owner")),
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    assert_eq!(r.json()["runs"].as_array().unwrap().len(), 0);
    // a gated branch stays protected
    let r = patch_json(
        app,
        "owner",
        "/api/v1/datasets/br/branches/main",
        r#"{"protected":false}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert_eq!(r.json()["code"], "gate-suites-required");
}

/// The `sparkles::audit` records written while the guard is held, as JSON.
fn gate_audit(buf: &Buf) -> Vec<J> {
    audit_records(buf)
        .into_iter()
        .map(|j| j["fields"].clone())
        .filter(|f| f["event"] == "gate_override" || f["event"] == "gate_override_refused")
        .collect()
}

/// The head of branch `name` of `br`.
async fn gate_head(app: &Router, name: &str) -> u64 {
    get_as(
        app,
        &format!("/api/v1/datasets/br/branches/{name}"),
        Some(&b("owner")),
    )
    .await
    .json()["head"]
        .as_u64()
        .unwrap()
}

/// The id of branch `name` of `br`.
async fn gate_branch_id(app: &Router, name: &str) -> String {
    get_as(
        app,
        &format!("/api/v1/datasets/br/branches/{name}"),
        Some(&b("owner")),
    )
    .await
    .json()["id"]
        .as_str()
        .unwrap()
        .to_string()
}

/// A merge body from `dev` bound to the branches and heads now, with a gate override of
/// `checks`.
async fn override_body(app: &Router, checks: &str) -> String {
    let (src, tgt) = (gate_head(app, "dev").await, gate_head(app, "main").await);
    let (sid, tid) = (
        gate_branch_id(app, "dev").await,
        gate_branch_id(app, "main").await,
    );
    format!(
        r#"{{"source":"dev","expect":{{"source":{src},"target":{tgt},"sourceId":"{sid}","targetId":"{tid}"}},"gateOverride":{{"reason":"known exception","checks":{checks}}}}}"#
    )
}

/// Merge `body` into `br` as the owner's task, and wait for the task to end.
async fn merge_task(app: &Router, st: &AppState, body: &str) -> sparkles_runtime::state::Task {
    let r = call(
        app,
        "POST",
        "/api/v1/datasets/br/merge",
        &[
            ("authorization", &b("owner")),
            ("content-type", "application/json"),
            ("prefer", "respond-async"),
        ],
        body,
    )
    .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    wait_task(st, r.json()["id"].as_str().unwrap()).await
}

/// C31 (item 1136): an accepted gate override writes one `gate_override` audit event
/// whether the merge answers at once or runs as a task, and an override that does not
/// merge writes `gate_override_refused` with the refusal's code: a caller without
/// `admin`, an override that does not cover the verdict, on both paths.
#[tokio::test]
async fn gate_overrides_are_audited_on_both_merge_paths_and_when_refused() {
    let s = gated_branch_server(&format!(
        r#"
[[users]]
name = "writer"
password = "{}"
datasets = {{ br = "write" }}
"#,
        user_pw("writer"),
    ))
    .await;
    let app = &s.app;
    let owner = b("owner");
    let all = r#"["urn:example:release#no-bad"]"#;
    let wrong = r#"["urn:example:other"]"#;
    let st = &s.state;
    let buf = Buf::default();
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_max_level(tracing::Level::INFO)
        .with_writer(buf.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    tracing::callsite::rebuild_interest_cache();

    let r = update_as(app, "br@dev", &owner, "INSERT DATA { <urn:x> a <urn:Bad> }").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    // a caller without admin on the target
    let r = post_json(
        app,
        "writer",
        "/api/v1/datasets/br/merge",
        &override_body(app, all).await,
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let events = gate_audit(&buf);
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0]["event"], "gate_override_refused");
    assert_eq!(events[0]["principal"], "user:writer");
    assert_eq!(events[0]["code"], "forbidden");
    assert_eq!(events[0]["target_branch"], "main");
    // a caller refused by the merge's own access check, before the admin check
    let r = post_json(
        app,
        "graphy",
        "/api/v1/datasets/br/merge",
        &override_body(app, all).await,
    )
    .await;
    assert!(
        matches!(r.status, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
        "{}",
        r.text()
    );
    let events = gate_audit(&buf);
    assert_eq!(events.len(), 2, "{events:?}");
    assert_eq!(events[1]["event"], "gate_override_refused");
    assert_eq!(events[1]["principal"], "user:graphy");
    assert!(
        events[1]["code"] == "forbidden" || events[1]["code"] == "not-found",
        "{events:?}"
    );
    let skipped = |all: Vec<J>| -> Vec<J> { all.into_iter().skip(1).collect() };
    // an override that does not cover the verdict, answered at once and as a task
    let r = post_json(
        app,
        "owner",
        "/api/v1/datasets/br/merge",
        &override_body(app, wrong).await,
    )
    .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.text());
    let task = merge_task(app, st, &override_body(app, wrong).await).await;
    assert_eq!(task.state, "failed", "{task:?}");
    let events = skipped(gate_audit(&buf));
    assert_eq!(events.len(), 3, "{events:?}");
    for e in &events[1..] {
        assert_eq!(e["event"], "gate_override_refused");
        assert_eq!(e["principal"], "user:owner");
        assert_eq!(e["code"], "gate-failed");
    }
    // an accepted override as a task, then at once: one event each
    let before = gate_head(app, "main").await;
    let task = merge_task(app, st, &override_body(app, all).await).await;
    assert_ne!(task.state, "failed", "{task:?}");
    assert!(gate_head(app, "main").await > before);
    let events = skipped(gate_audit(&buf));
    assert_eq!(events.len(), 4, "{events:?}");
    assert_eq!(events[3]["event"], "gate_override");
    assert_eq!(events[3]["principal"], "user:owner");
    assert_eq!(events[3]["reason"], "known exception");
    let r = update_as(app, "br@dev", &owner, "INSERT DATA { <urn:y> a <urn:Bad> }").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = post_json(
        app,
        "owner",
        "/api/v1/datasets/br/merge",
        &override_body(app, all).await,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["gate"]["overridden"]["principal"], "user:owner");
    let events = skipped(gate_audit(&buf));
    assert_eq!(events.len(), 5, "{events:?}");
    assert_eq!(events[4]["event"], "gate_override");
    assert_eq!(events[4]["principal"], "user:owner");
}

/// C31 (item 1136): the task of a merge shows the gate verdict and the conflicts of both
/// branches, so a reader of `main` alone does not see the task of a merge between other
/// branches, while a reader of both does.
#[tokio::test]
async fn merge_tasks_are_visible_only_to_readers_of_both_branches() {
    let s = br_server(&format!(
        r#"
[[users]]
name = "mainreader"
password = "{}"
[[users.grants]]
dataset = "br"
level = "read"
branches = ["main"]
"#,
        user_pw("mainreader"),
    ));
    let app = &s.app;
    let owner = b("owner");
    let r = update_as(app, "br", &owner, "INSERT DATA { <urn:a> <urn:p> <urn:o> }").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    create_branches(app, &["dev", "devtarget"]).await;
    let r = update_as(
        app,
        "br@dev",
        &owner,
        "INSERT DATA { <urn:secret> <urn:p> <urn:o> }",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let task = merge_task(app, &s.state, r#"{"source":"dev","target":"devtarget"}"#).await;
    assert_ne!(task.state, "failed", "{task:?}");
    let id = task.id;
    let uri = format!("/api/v1/server/tasks/{id}");
    let hidden = get_as(app, &uri, Some(&b("mainreader"))).await;
    assert_eq!(hidden.status, StatusCode::NOT_FOUND, "{}", hidden.text());
    let listed = get_as(app, "/$/tasks", Some(&b("mainreader"))).await;
    assert!(
        !listed.text().contains(&id),
        "the merge task is listed: {}",
        listed.text()
    );
    let seen = get_as(app, &uri, Some(&owner)).await;
    assert_eq!(seen.status, StatusCode::OK, "{}", seen.text());
}

/// C31 (item 1136): a merge task names the incarnations of its branches, so once a
/// branch is deleted and listed again under its name, a grant on that name no longer
/// shows the old task's verdict and conflicts.
#[tokio::test]
async fn merge_task_detail_does_not_follow_a_reused_branch_name() {
    let s = br_server(&format!(
        r#"
[[users]]
name = "devreader"
password = "{}"
[[users.grants]]
dataset = "br"
level = "read"
branches = ["dev", "devtarget"]
"#,
        user_pw("devreader"),
    ));
    let app = &s.app;
    let owner = b("owner");
    let r = update_as(app, "br", &owner, "INSERT DATA { <urn:a> <urn:p> <urn:o> }").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    create_branches(app, &["dev", "devtarget"]).await;
    let r = update_as(
        app,
        "br@dev",
        &owner,
        "INSERT DATA { <urn:secret> <urn:p> <urn:o> }",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let task = merge_task(app, &s.state, r#"{"source":"dev","target":"devtarget"}"#).await;
    assert_ne!(task.state, "failed", "{task:?}");
    let id = task.id;
    let uri = format!("/api/v1/server/tasks/{id}");
    let reader = b("devreader");
    let seen = get_as(app, &uri, Some(&reader)).await;
    assert_eq!(seen.status, StatusCode::OK, "{}", seen.text());
    // dev is deleted and listed again under its name
    let ds = s.state.datasets().get("br").cloned().unwrap();
    ds.store
        .delete_branch_with(
            "dev",
            &sparkles::branch::DeleteOptions {
                force: true,
                ..Default::default()
            },
        )
        .unwrap();
    ds.store
        .create_branch("dev", &sparkles::branch::BranchOptions::default())
        .unwrap();
    let hidden = get_as(app, &uri, Some(&reader)).await;
    assert_eq!(hidden.status, StatusCode::NOT_FOUND, "{}", hidden.text());
    let listed = get_as(app, "/$/tasks", Some(&reader)).await;
    assert!(
        !listed.text().contains(&id),
        "the merge task is listed: {}",
        listed.text()
    );
}

/// C31 (item 1136): a merge's dry run answers with the verdict it would merge under,
/// for a passing gate and for a failing one that an override covers, and merges
/// nothing.
#[tokio::test]
async fn gated_dry_runs_return_their_verdict() {
    let s = gated_branch_server("").await;
    let app = &s.app;
    let owner = b("owner");
    let r = update_as(
        app,
        "br@dev",
        &owner,
        "INSERT DATA { <urn:x> a <urn:Good> }",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let before = gate_head(app, "main").await;
    let r = post_json(
        app,
        "owner",
        "/api/v1/datasets/br/merge",
        r#"{"source":"dev","dryRun":true}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["merge"]["gate"]["passed"], true, "{}", r.text());
    let r = update_as(app, "br@dev", &owner, "INSERT DATA { <urn:y> a <urn:Bad> }").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let mut body: J =
        serde_json::from_str(&override_body(app, r#"["urn:example:release#no-bad"]"#).await)
            .unwrap();
    body["dryRun"] = J::Bool(true);
    let r = post_json(app, "owner", "/api/v1/datasets/br/merge", &body.to_string()).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["merge"]["gate"]["passed"], false, "{}", r.text());
    assert_eq!(
        r.json()["merge"]["gate"]["overridden"]["principal"],
        "user:owner"
    );
    assert_eq!(gate_head(app, "main").await, before, "a dry run merged");
}

/// The ontology import map is shared by every branch of a dataset, so an administrator
/// whose grant covers only some branches can read it but cannot change it, by a patch,
/// a catalog, an explicit fetch or a read with `imports=fetch` on a branch it covers.
#[tokio::test]
async fn a_branch_scoped_admin_cannot_change_the_shared_import_map() {
    let s = br_server(&format!(
        r#"
[[users]]
name = "devadmin"
password = "{pw}"
[[users.grants]]
dataset = "br"
level = "admin"
branches = ["dev*"]
"#,
        pw = user_pw("devadmin"),
    ));
    let app = &s.app;
    create_branches(app, &["dev"]).await;
    let owner = b("owner");
    let devadmin = b("devadmin");
    let before = get_as(app, "/api/v1/datasets/br/ontology/imports", Some(&owner)).await;
    assert_eq!(before.status, StatusCode::OK, "{}", before.text());
    let revision = before.json()["revision"].as_str().unwrap().to_string();
    // the grant covers dev, so the route admits it there and reads the map
    let r = get_as(
        app,
        "/api/v1/datasets/br/ontology/imports?branch=dev",
        Some(&devadmin),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = call(
        app,
        "PATCH",
        "/api/v1/datasets/br/ontology/imports?branch=dev",
        &[
            ("authorization", &devadmin),
            ("content-type", "application/json"),
            ("if-match", &revision),
        ],
        r#"{"set": {"http://ex/x": "http://ex/g"}}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    for uri in [
        "/api/v1/datasets/br/ontology/imports/fetch?branch=dev",
        "/api/v1/datasets/br/ontology/imports/catalog?branch=dev",
    ] {
        let r = post_json(app, "devadmin", uri, r#"{"iri": "http://ex/far"}"#).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{uri}: {}", r.text());
    }
    let r = get_as(
        app,
        "/api/v1/datasets/br/ontology?branch=dev&imports=fetch",
        Some(&devadmin),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    let after = get_as(app, "/api/v1/datasets/br/ontology/imports", Some(&owner)).await;
    assert_eq!(after.json()["entries"], serde_json::json!([]));
    assert_eq!(after.json()["revision"], before.json()["revision"]);
    // an administrator of every branch changes it from a branch
    let r = call(
        app,
        "PATCH",
        "/api/v1/datasets/br/ontology/imports?branch=dev",
        &[
            ("authorization", &owner),
            ("content-type", "application/json"),
            ("if-match", &revision),
        ],
        r#"{"set": {"http://ex/x": "http://ex/g"}}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
}

#[tokio::test]
async fn whoami_uses_the_selected_branch_without_exposing_grant_patterns() {
    let s = br_server(&format!(
        r#"
[[users]]
name = "editor"
password = "{}"
datasets = {{ br = "read" }}
[[users.grants]]
dataset = "br"
level = "write"
branches = ["dev*"]
graphs = ["urn:allowed"]
"#,
        user_pw("editor")
    ));
    for (suffix, branch, level) in [
        ("", "main", "read"),
        ("?branch=dev2", "dev2", "write"),
        ("?branch=other", "other", "read"),
    ] {
        let r = get_as(
            &s.app,
            &format!("/api/v1/auth/me{suffix}"),
            Some(&b("editor")),
        )
        .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        assert_eq!(r.json()["datasets"]["br"], level);
        assert_eq!(r.json()["branch"], branch);
        assert_eq!(
            r.json()["restricted"]["br"]["graphs"]
                .as_bool()
                .unwrap_or(false),
            branch == "dev2"
        );
        assert!(!r.text().contains("urn:allowed"));
        assert!(!r.text().contains("dev*"));
    }
    let r = get_as(&s.app, "/api/v1/auth/me?branch=*", Some(&b("editor"))).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn mapping_cancellation_checks_the_recorded_branch() {
    let s = br_server(&format!(
        r#"
[[users]]
name = "mainadmin"
password = "{}"
[[users.grants]]
dataset = "br"
level = "admin"
branches = ["main"]
[[users.grants]]
dataset = "br"
level = "read"
branches = ["dev"]

[[users]]
name = "devadmin"
password = "{}"
[[users.grants]]
dataset = "br"
level = "admin"
branches = ["dev"]
"#,
        user_pw("mainadmin"),
        user_pw("devadmin"),
    ));
    create_branches(&s.app, &["dev"]).await;
    let ds = s.state.get("br").unwrap();
    let (release, wait) = std::sync::mpsc::channel();
    let (finished, done) = tokio::sync::oneshot::channel();
    let task = s.state.start_task_branches(
        s.state.next_task_id(),
        "mapping",
        "br",
        ds.store.owner_dataset_id(),
        vec![("dev".into(), ds.store.branch_id_of("dev").unwrap())],
        move |h| {
            wait.recv_timeout(std::time::Duration::from_secs(30))?;
            let _ = finished.send(h.is_cancelled());
            Ok("done".into())
        },
    );
    let uri = format!("/api/v1/server/tasks/{}", task.id);
    let main = b("mainadmin");
    assert_eq!(
        get_as(&s.app, &uri, Some(&main)).await.status,
        StatusCode::OK
    );
    let denied = call(
        &s.app,
        "POST",
        &format!("{uri}/cancel"),
        &[("authorization", &main)],
        "",
    )
    .await;
    assert_eq!(denied.status, StatusCode::FORBIDDEN, "{}", denied.text());
    assert!(!task.cancel.load(std::sync::atomic::Ordering::Acquire));
    let allowed = call(
        &s.app,
        "POST",
        &format!("{uri}/cancel"),
        &[("authorization", &b("devadmin"))],
        "",
    )
    .await;
    assert_eq!(allowed.status, StatusCode::ACCEPTED, "{}", allowed.text());
    release.send(()).unwrap();
    assert!(done.await.unwrap());
}

/// An export belongs to the branch it reads: that branch's admins see and cancel it, and
/// an admin of `main` alone does not.
#[tokio::test]
async fn export_cancellation_checks_the_exported_branch() {
    let user = |name: &str, grants: &[(&str, &str)]| {
        let mut user = format!(
            "[[users]]\nname = \"{name}\"\npassword = \"{}\"\n",
            user_pw(name)
        );
        for (branch, level) in grants {
            user += &format!(
                "[[users.grants]]\ndataset = \"br\"\nlevel = \"{level}\"\nbranches = [\"{branch}\"]\n"
            );
        }
        user
    };
    let s = br_server(&format!(
        "{}{}{}",
        user("mainadmin", &[("main", "admin")]),
        user("reader", &[("main", "admin"), ("dev", "read")]),
        user("devadmin", &[("dev", "admin")]),
    ));
    // larger than what a response queues while nobody reads it
    let text = "x".repeat(16 << 10);
    let data: String = (0..400)
        .map(|i| format!("<urn:s{i}> <urn:p> \"{i}{text}\" .\n"))
        .collect();
    let main = s.state.get("br").unwrap();
    crate::auth_test_support::load_rdf(&main.store, &data, oxrdfio::RdfFormat::Turtle);
    create_branches(&s.app, &["dev"]).await;
    let request = |user: &str, uri: &str| {
        Request::get(uri)
            .header("authorization", b(user))
            .extension(ConnectInfo(crate::auth_test_support::default_peer()))
            .body(Body::empty())
            .unwrap()
    };
    let uri = "/api/v1/datasets/br/archive?branch=dev";
    let refused = s.app.clone().oneshot(request("reader", uri)).await.unwrap();
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);
    let export = request("devadmin", uri);
    let export = s.app.clone().oneshot(export).await.unwrap();
    assert_eq!(export.status(), StatusCode::OK);
    let task = {
        let tasks = s.state.tasks.lock();
        tasks.iter().find(|t| t.kind == "export").unwrap().clone()
    };
    assert!(task.active(), "{task:?}");
    let uri = format!("/api/v1/server/tasks/{}", task.id);
    for (user, seen, cancelled) in [
        ("mainadmin", StatusCode::NOT_FOUND, StatusCode::NOT_FOUND),
        ("reader", StatusCode::OK, StatusCode::FORBIDDEN),
        ("devadmin", StatusCode::OK, StatusCode::ACCEPTED),
    ] {
        let user_auth = b(user);
        let r = get_as(&s.app, &uri, Some(&user_auth)).await;
        assert_eq!(r.status, seen, "{user}: {}", r.text());
        assert!(!task.cancel.load(Ordering::Acquire), "{user}");
        let auth = [("authorization", user_auth.as_str())];
        let r = call(&s.app, "POST", &format!("{uri}/cancel"), &auth, "").await;
        assert_eq!(r.status, cancelled, "{user}: {}", r.text());
    }
    assert!(task.cancel.load(Ordering::Acquire));
    assert!(
        axum::body::to_bytes(export.into_body(), usize::MAX)
            .await
            .is_err()
    );
}

const PEOPLE_MAPPING: &str = r#"mappings:
  person:
    sources:
      - [people.csv~csv]
    s: http://ex/person/$(id)
    po:
      - [http://ex/name, $(name)]
"#;

/// Two callers that write only the graph `graph` of `br`, and a reader of all of it.
fn graph_writers(graph: &str) -> String {
    let writer = |name: &str| {
        format!(
            r#"
[[users]]
name = "{name}"
password = "{}"
[[users.grants]]
dataset = "br"
level = "write"
graphs = ["{graph}"]
"#,
            user_pw(name)
        )
    };
    format!(
        "{}{}\n[[users]]\nname = \"reader\"\npassword = \"{}\"\ndatasets = {{ br = \"read\" }}\n",
        writer("ann"),
        writer("ben"),
        user_pw("reader")
    )
}

async fn put_people_mapping(app: &Router) {
    let r = call(
        app,
        "PUT",
        "/api/v1/datasets/br/mappings/people",
        &[
            ("authorization", &b("owner")),
            ("content-type", "application/yaml"),
        ],
        PEOPLE_MAPPING,
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
}

/// Runs the stored mapping into `http://ex/g`, with `more` parameters.
async fn run_people(app: &Router, user: &str, more: &str) -> R {
    let body = "--part\r\nContent-Disposition: form-data; name=\"file\"; \
                filename=\"people.csv\"\r\n\r\nid,name\n1,Ann\n2,Bo\n\r\n--part--\r\n";
    call(
        app,
        "POST",
        &format!("/api/v1/datasets/br/mappings/people/run?graph=http://ex/g{more}"),
        &[
            ("authorization", &b(user)),
            ("content-type", "multipart/form-data; boundary=part"),
        ],
        body,
    )
    .await
}

/// Takes the only task slot until the returned sender sends or is dropped.
fn hold_tasks(s: &AuthServer) -> std::sync::mpsc::Sender<()> {
    s.state.task_queue.set_max(1);
    let (release, wait) = std::sync::mpsc::channel();
    s.state.start_task("hold", "br", move |_| {
        let _ = wait.recv_timeout(std::time::Duration::from_secs(60));
        Ok("released".into())
    });
    release
}

/// The work of a task that runs until it is cancelled, for at most a minute. Backup tasks
/// start beside the queue that [`hold_tasks`] fills, so they need this to stay active.
fn until_cancelled(h: &sparkles_runtime::state::TaskHandle) -> anyhow::Result<String> {
    let t0 = std::time::Instant::now();
    while t0.elapsed() < std::time::Duration::from_secs(60) {
        if h.is_cancelled() {
            return Err(sparkles::Error::Cancelled.into());
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    Ok("done".into())
}

/// The state of task `id` once it ended. The wait takes real time, since these tests
/// pause the clock of the runtime.
fn ended(s: &AuthServer, id: &str) -> sparkles_runtime::state::Task {
    for _ in 0..3000 {
        let task = s.state.tasks.lock().iter().find(|t| t.id == id).cloned();
        if let Some(t) = task.filter(|t| !t.active()) {
            return t;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("task {id} did not end");
}

async fn task_statuses(app: &Router, user: &str, uri: &str) -> (StatusCode, StatusCode) {
    let auth = b(user);
    let get = get_as(app, uri, Some(&auth)).await.status;
    (get, cancel_task_as(app, uri, &auth).await.status)
}

#[tokio::test(start_paused = true)]
async fn a_graph_limited_caller_follows_and_cancels_only_its_own_mapping_run() {
    let s = br_server(&graph_writers("http://ex/g"));
    put_people_mapping(&s.app).await;
    let release = hold_tasks(&s);
    let r = run_people(&s.app, "ann", "").await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    assert_eq!(r.json()["kind"], "mapping");
    assert_eq!(r.json()["state"], "queued");
    let id = r.json()["id"].as_str().unwrap().to_string();
    let uri = format!("/api/v1/server/tasks/{id}");
    // the starter sees its own run and no other task of the branch
    let listed = |r: R| -> Vec<String> {
        let tasks = r.json();
        let tasks = tasks.as_array().unwrap().iter();
        tasks
            .map(|t| t["id"].as_str().unwrap().to_string())
            .collect()
    };
    let r = get_as(&s.app, "/$/tasks", Some(&b("ann"))).await;
    assert_eq!(listed(r), [id.as_str()]);
    let r = get_as(&s.app, "/$/tasks", Some(&b("ben"))).await;
    assert!(listed(r).is_empty());
    // the same grants do not make another caller the starter
    assert_eq!(
        task_statuses(&s.app, "ben", &uri).await,
        (StatusCode::NOT_FOUND, StatusCode::NOT_FOUND)
    );
    // a reader of the whole branch sees the run and may not cancel it
    assert_eq!(
        task_statuses(&s.app, "reader", &uri).await,
        (StatusCode::OK, StatusCode::FORBIDDEN)
    );
    assert!(
        s.state
            .tasks
            .lock()
            .iter()
            .any(|t| t.id == id && t.active())
    );
    assert_eq!(
        task_statuses(&s.app, "ann", &uri).await,
        (StatusCode::OK, StatusCode::ACCEPTED)
    );
    assert_eq!(ended(&s, &id).state, "cancelled");
    release.send(()).unwrap();
    let r = get_as(
        &s.app,
        "/api/v1/datasets/br/mappings/people",
        Some(&b("owner")),
    )
    .await;
    assert!(r.json()["lastRun"].is_null(), "{}", r.text());
}

#[tokio::test(start_paused = true)]
async fn a_graph_limited_caller_reads_the_counts_of_its_finished_mapping_run() {
    let s = br_server(&graph_writers("http://ex/g"));
    put_people_mapping(&s.app).await;
    let release = hold_tasks(&s);
    // a preview needs its report on the connection and never waits for a task slot
    let r = run_people(&s.app, "ann", "&dryRun=true").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = run_people(&s.app, "ann", "").await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    let id = r.json()["id"].as_str().unwrap().to_string();
    release.send(()).unwrap();
    assert_eq!(ended(&s, &id).state, "done");
    let r = get_as(
        &s.app,
        &format!("/api/v1/server/tasks/{id}"),
        Some(&b("ann")),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let task = r.json();
    let detail = &task["detail"];
    assert_eq!(detail["mapping"], "people");
    assert_eq!(detail["rows"], 2);
    assert_eq!(detail["quads"], 2);
    // a run that writes outside the caller's graphs fails without a trace of why
    let release = hold_tasks(&s);
    let r = run_people(&s.app, "ann", "2").await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    let id = r.json()["id"].as_str().unwrap().to_string();
    release.send(()).unwrap();
    assert_eq!(ended(&s, &id).state, "failed");
    let r = get_as(
        &s.app,
        &format!("/api/v1/server/tasks/{id}"),
        Some(&b("ann")),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert!(
        r.json()["message"]
            .as_str()
            .unwrap()
            .starts_with("mapping run failed (HTTP "),
        "{}",
        r.text()
    );
    assert!(!r.text().contains("http://ex/"), "{}", r.text());
}

#[tokio::test(start_paused = true)]
async fn a_changed_grant_or_branch_ends_the_starters_hold_on_a_mapping_run() {
    let s = br_server(&graph_writers("http://ex/g"));
    create_branches(&s.app, &["dev"]).await;
    put_people_mapping(&s.app).await;
    let release = hold_tasks(&s);
    let mut uris = Vec::new();
    for branch in ["", "&branch=dev"] {
        let r = run_people(&s.app, "ann", branch).await;
        assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
        uris.push(format!(
            "/api/v1/server/tasks/{}",
            r.json()["id"].as_str().unwrap()
        ));
    }
    let ann = b("ann");
    for uri in &uris {
        let r = get_as(&s.app, uri, Some(&ann)).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    }
    // the name `dev` now lists another branch
    let r = delete_as(&s.app, "/api/v1/datasets/br/branches/dev", &b("owner")).await;
    assert!(r.status.is_success(), "{}", r.text());
    create_branches(&s.app, &["dev"]).await;
    assert_eq!(
        task_statuses(&s.app, "ann", &uris[1]).await,
        (StatusCode::NOT_FOUND, StatusCode::NOT_FOUND)
    );
    // ann now writes another graph
    s.write_config(&Fixture {
        extra: format!("{}\n{}", users(), graph_writers("http://ex/other")),
        ..Default::default()
    });
    s.auth().reload().unwrap();
    assert_eq!(
        task_statuses(&s.app, "ann", &uris[0]).await,
        (StatusCode::NOT_FOUND, StatusCode::NOT_FOUND)
    );
    assert!(s.state.tasks.lock().iter().any(|t| {
        uris[0].ends_with(&format!("/{}", t.id))
            && !t.cancel.load(std::sync::atomic::Ordering::Acquire)
    }));
    drop(release);
}

#[tokio::test(start_paused = true)]
async fn a_renamed_branch_ends_a_queued_mapping_run_and_its_starters_hold() {
    for back in [false, true] {
        let s = br_server(&graph_writers("http://ex/g"));
        create_branches(&s.app, &["dev"]).await;
        put_people_mapping(&s.app).await;
        let release = hold_tasks(&s);
        let r = run_people(&s.app, "ann", "&branch=dev").await;
        assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
        let id = r.json()["id"].as_str().unwrap().to_string();
        let uri = format!("/api/v1/server/tasks/{id}");
        let r = get_as(&s.app, &uri, Some(&b("ann"))).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        let ds = s.state.get("br").unwrap();
        ds.store.rename_branch("dev", "away").unwrap();
        if back {
            ds.store.rename_branch("away", "dev").unwrap();
        }
        for user in ["ann", "reader"] {
            assert_eq!(
                task_statuses(&s.app, user, &uri).await,
                (StatusCode::NOT_FOUND, StatusCode::NOT_FOUND),
                "{user}, back {back}"
            );
        }
        release.send(()).unwrap();
        let task = ended(&s, &id);
        assert_eq!(task.state, "failed", "back {back}");
        assert_eq!(
            task.message.as_deref(),
            Some("mapping run failed (HTTP 412 Precondition Failed)"),
            "back {back}"
        );
        let name = if back { "dev" } else { "away" };
        let branch = s.state.branch_dataset(&ds, name).unwrap();
        assert_eq!(branch.store.snapshot().len(), 0, "back {back}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_queued_mapping_run_does_not_publish_after_its_grants_change() {
    let s = br_server(&graph_writers("http://ex/g"));
    put_people_mapping(&s.app).await;
    let release = hold_tasks(&s);
    let r = run_people(&s.app, "ann", "").await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    let id = r.json()["id"].as_str().unwrap().to_string();
    s.write_config(&Fixture {
        extra: format!("{}\n{}", users(), graph_writers("http://ex/other")),
        ..Default::default()
    });
    s.auth().reload().unwrap();
    release.send(()).unwrap();
    assert_eq!(ended(&s, &id).state, "failed");
    let ds = s.state.get("br").unwrap();
    assert_eq!(ds.store.snapshot().len(), 0);
}

#[cfg(feature = "ontology")]
#[tokio::test]
async fn semantic_diff_requires_branch_and_graph_access_on_both_sides() {
    let s = br_server(&format!(
        r#"
[[users]]
name = "split"
password = "{}"
[[users.grants]]
dataset = "br"
level = "read"
branches = ["dev"]
graphs = ["http://ex/g"]
[[users.grants]]
dataset = "br"
level = "read"
branches = ["main"]
graphs = ["http://ex/secret"]
"#,
        user_pw("split")
    ));
    create_branches(&s.app, &["dev"]).await;
    for (a, b) in [("main", "dev"), ("dev", "main")] {
        let url = format!(
            "/api/v1/datasets/br/ontology/diff?branch=dev&semantic=true&fromBranch={a}&toBranch={b}&from=0&graph=http://ex/g"
        );
        for (user, expected) in [
            ("devs", StatusCode::NOT_FOUND),
            ("split", StatusCode::NOT_FOUND),
            ("graphy", StatusCode::OK),
        ] {
            let r = get_as(&s.app, &url, Some(&super::b(user))).await;
            assert_eq!(r.status, expected, "{user} {url}: {}", r.text());
        }
    }
}

/// The validation tasks of a branch are cancelled with what starting them needs on it.
#[tokio::test]
async fn an_admin_of_one_branch_cancels_its_validation_tasks() {
    let s = br_server(&format!(
        r#"
[[users]]
name = "keeper"
password = "{}"
[[users.grants]]
dataset = "br"
level = "admin"
branches = ["dev"]
"#,
        user_pw("keeper")
    ));
    create_branches(&s.app, &["dev", "other"]).await;
    let ds = s.state.get("br").unwrap();
    let start = |kind: &str, branch: &str| {
        let id = s.state.next_task_id();
        let on = (branch.to_string(), ds.store.branch_id_of(branch).unwrap());
        s.state.start_task_branches(
            id.clone(),
            kind,
            "br",
            ds.store.owner_dataset_id(),
            vec![on],
            until_cancelled,
        );
        format!("/api/v1/server/tasks/{id}")
    };
    let dev = start("backfill", "dev");
    // `write` on the branch shows the task and does not cancel it
    let r = cancel_task_as(&s.app, &dev, &b("devs")).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    let r = cancel_task_as(&s.app, &dev, &b("keeper")).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    // another branch's task is not shown
    let other = start("backfill", "other");
    let r = cancel_task_as(&s.app, &other, &b("keeper")).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
    let r = cancel_task_as(&s.app, &other, &b("owner")).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    // a reader starts a search, and so cancels it
    let search = start("introduced", "dev");
    let r = cancel_task_as(&s.app, &search, &b("devs")).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
}

#[tokio::test]
async fn archive_import_requires_admin_on_destination_main() {
    let s = br_server(&format!(
        r#"
[[users]]
name = "keeper"
password = "{}"
datasets = {{ br = "admin" }}
[[users.grants]]
dataset = "copy"
level = "admin"
branches = ["dev"]
"#,
        user_pw("keeper")
    ));
    create_branches(&s.app, &["dev"]).await;
    let r = post_json(
        &s.app,
        "keeper",
        "/api/v1/datasets/br/clone?branch=dev",
        r#"{"name":"copy","remote":{"url":"http://127.0.0.1:1/br"}}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    assert!(
        r.text().contains("target admin access required"),
        "{}",
        r.text()
    );
    assert!(s.state.get("copy").is_none());
}

/// An index build or a clone of a selected branch belongs to that branch: the readers of
/// another branch, `main` included, neither see nor cancel it.
#[tokio::test(start_paused = true)]
async fn a_task_on_a_selected_branch_follows_the_grants_on_that_branch() {
    let admin = |name: &str, branch: &str| {
        format!(
            r#"
[[users]]
name = "{name}"
password = "{}"
[[users.grants]]
dataset = "br"
level = "admin"
branches = ["{branch}"]
"#,
            user_pw(name)
        )
    };
    // a clone needs `admin` on the dataset it creates
    let starter = format!(
        "\n[[users]]\nname = \"starter\"\npassword = \"{}\"\ndatasets = {{ br = \"admin\", copy = \"admin\" }}\n",
        user_pw("starter")
    );
    let s = br_server(&format!(
        "{}{}{starter}",
        admin("onmain", "main"),
        admin("ondev", "dev")
    ));
    create_branches(&s.app, &["dev"]).await;
    let release = hold_tasks(&s);
    let mut starts = vec![("clone", "/api/v1/datasets/br/clone", r#"{"name":"copy"}"#)];
    if cfg!(feature = "text") {
        starts.push(("text-rebuild", "/api/v1/datasets/br/indexes/text", ""));
    }
    if cfg!(feature = "geo") {
        starts.push(("geo-index", "/api/v1/datasets/br/indexes/geo", ""));
    }
    // the dump of Fuseki's `/$/backup`, which a request without a JSON body starts
    if cfg!(feature = "backup") {
        starts.push(("backup", "/$/backups/br", ""));
    }
    starts.push((
        "vector-index",
        "/api/v1/datasets/br/indexes/vector/v",
        r#"{"predicate":"urn:vector","dimension":3}"#,
    ));
    for (kind, uri, body) in starts {
        for (query, insider, outsider) in
            [("?branch=dev", "ondev", "onmain"), ("", "onmain", "ondev")]
        {
            let uri = format!("{uri}{query}");
            let r = if kind == "clone" {
                post_json(&s.app, "starter", &uri, body).await
            } else if kind == "backup" {
                let auth = b("starter");
                call(&s.app, "POST", &uri, &[("authorization", &auth)], body).await
            } else {
                put_json(&s.app, "starter", &uri, body).await
            };
            assert!(r.status.is_success(), "{uri}: {}", r.text());
            let started = r.json();
            // A vector index answers with its status beside the task. In a task itself,
            // `task` is Fuseki's name of its kind.
            let task = started
                .get("task")
                .filter(|t| t.is_object())
                .unwrap_or(&started);
            assert_eq!(task["kind"], kind, "{uri}");
            let id = task["id"].as_str().unwrap().to_string();
            for (user, sees) in [(insider, true), (outsider, false), ("owner", true)] {
                let r = get_as(&s.app, "/$/tasks", Some(&b(user))).await;
                let tasks = r.json();
                let listed = tasks.as_array().unwrap().iter().any(|t| t["id"] == *id);
                assert_eq!(listed, sees, "{uri} listed for {user}");
            }
            let task = format!("/api/v1/server/tasks/{id}");
            assert_eq!(
                task_statuses(&s.app, outsider, &task).await,
                (StatusCode::NOT_FOUND, StatusCode::NOT_FOUND),
                "{uri} as {outsider}"
            );
            assert_eq!(
                task_statuses(&s.app, insider, &task).await,
                (StatusCode::OK, StatusCode::ACCEPTED),
                "{uri} as {insider}"
            );
            assert_eq!(ended(&s, &id).state, "cancelled", "{uri}");
        }
    }
    release.send(()).unwrap();
}

/// The readers of the dataset that a restore or a clone creates see its task after the source
/// branch was replaced. An admin of the new branch of that name does not cancel the work on
/// the old one.
#[tokio::test(start_paused = true)]
async fn a_reused_branch_name_does_not_cancel_the_restore_of_the_old_branch() {
    let user = |name: &str, branch_level: &str| {
        format!(
            r#"
[[users]]
name = "{name}"
password = "{}"
[[users.grants]]
dataset = "copy"
level = "read"
[[users.grants]]
dataset = "br"
level = "{branch_level}"
branches = ["dev"]
"#,
            user_pw(name)
        )
    };
    let s = br_server(&format!(
        "{}{}
[[users]]
name = \"both\"
password = \"{}\"
datasets = {{ br = \"admin\", copy = \"admin\" }}

[[users]]
name = \"operator\"
password = \"{}\"
server = [\"server-admin\"]
",
        user("devadmin", "admin"),
        user("devreader", "read"),
        user_pw("both"),
        user_pw("operator"),
    ));
    let main = s.state.get("br").unwrap();
    for kind in ["backup-restore", "clone"] {
        create_branches(&s.app, &["dev"]).await;
        let start = || {
            let dev = s.state.branch_dataset(&main, "dev").unwrap();
            let scope = sparkles_runtime::state::BranchScope::of(&dev);
            assert!(scope.is_some());
            let id = s.state.next_task_id();
            s.state
                .start_task_on(id, kind, "br", scope, Some("copy"), true, until_cancelled)
        };
        let (current, old) = (start(), start());
        let uri = format!("/api/v1/server/tasks/{}", current.id);
        for (user, cancelled) in [
            ("devreader", StatusCode::FORBIDDEN),
            ("devadmin", StatusCode::ACCEPTED),
        ] {
            assert_eq!(
                task_statuses(&s.app, user, &uri).await,
                (StatusCode::OK, cancelled),
                "{kind} as {user}"
            );
        }
        // dev is deleted and listed again under its name
        let force = sparkles::branch::DeleteOptions {
            force: true,
            ..Default::default()
        };
        main.store.delete_branch_with("dev", &force).unwrap();
        create_branches(&s.app, &["dev"]).await;
        let uri = format!("/api/v1/server/tasks/{}", old.id);
        for user in ["devreader", "devadmin", "both"] {
            assert_eq!(
                task_statuses(&s.app, user, &uri).await,
                (StatusCode::OK, StatusCode::FORBIDDEN),
                "{kind} of the old branch as {user}"
            );
        }
        assert!(!old.cancel.load(Ordering::Acquire), "{kind}");
        assert_eq!(
            task_statuses(&s.app, "operator", &uri).await,
            (StatusCode::OK, StatusCode::ACCEPTED),
            "{kind} of the old branch as the server admin"
        );
        assert_eq!(ended(&s, &old.id).state, "cancelled", "{kind}");
        main.store.delete_branch_with("dev", &force).unwrap();
    }
}

/// A task's target is a dataset only when the task creates one. A backup may have the name
/// of a dataset that others read.
#[tokio::test(start_paused = true)]
async fn the_name_of_a_backup_shows_its_task_to_no_reader_of_that_dataset() {
    let s = br_server(&format!(
        r#"
[[users]]
name = "nightly"
password = "{}"
datasets = {{ nightly = "read" }}
"#,
        user_pw("nightly")
    ));
    let release = hold_tasks(&s);
    for (kind, sees) in [
        ("backup-create", false),
        ("backup-verify", false),
        ("backup-restore", true),
        ("clone", true),
    ] {
        let id = s.state.next_task_id();
        let target = Some("nightly");
        s.state
            .start_task_opts(id.clone(), kind, "br", target, true, |_| Ok("done".into()));
        let r = get_as(&s.app, "/$/tasks", Some(&b("nightly"))).await;
        let tasks = r.json();
        let listed = tasks.as_array().unwrap().iter().any(|t| t["id"] == *id);
        assert_eq!(listed, sees, "{kind}");
        let r = get_as(
            &s.app,
            &format!("/api/v1/server/tasks/{id}"),
            Some(&b("nightly")),
        )
        .await;
        let want = if sees {
            StatusCode::OK
        } else {
            StatusCode::NOT_FOUND
        };
        assert_eq!(r.status, want, "{kind}");
    }
    release.send(()).unwrap();
}

#[tokio::test]
async fn resolved_merge_requires_agreement_with_body_preview() {
    let s = br_server("");
    create_branches(&s.app, &["dev"]).await;
    let r = update_as(
        &s.app,
        "br@dev",
        &b("owner"),
        "INSERT DATA { <urn:a> <urn:b> <urn:c> }",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let before = head(&s.state, "br");
    for (query, body, status) in [
        (
            "false",
            r#"{"source":"dev","dryRun":true}"#,
            StatusCode::BAD_REQUEST,
        ),
        (
            "true",
            r#"{"source":"dev","dryRun":false}"#,
            StatusCode::BAD_REQUEST,
        ),
        ("true", r#"{"source":"dev"}"#, StatusCode::BAD_REQUEST),
        ("true", r#"{"source":"dev","dryRun":true}"#, StatusCode::OK),
    ] {
        let r = post_json(
            &s.app,
            "owner",
            &format!("/api/v1/datasets/br/merge?dryRun={query}"),
            body,
        )
        .await;
        assert_eq!(r.status, status, "{}", r.text());
        assert_eq!(head(&s.state, "br"), before);
    }
}

//! Grants limited to branches (F09 §6.1, A16): a grant with `branches` covers only those
//! branches, a branch it does not cover answers like one that does not exist, and a
//! grant limited to some graphs can neither create branches nor merge, and deletes only
//! the scratch branches it created.

use super::*;

fn users() -> String {
    let h = |pw: &str| hash_password_with(pw, 8, 1, 1).unwrap();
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
        owner = h("owner-pw"),
        devs = h("devs-pw"),
        graphy = h("graphy-pw"),
    )
}

fn json_call(user: &str) -> [(&'static str, String); 2] {
    [
        ("authorization", b(user)),
        ("content-type", "application/json".to_string()),
    ]
}

async fn post_json(app: &Router, user: &str, uri: &str, body: &str) -> R {
    let h = json_call(user);
    let h: Vec<(&str, &str)> = h.iter().map(|(k, v)| (*k, v.as_str())).collect();
    call(app, "POST", uri, &h, body).await
}

/// C18 A30: the agent template lets an agent write its own graphs on main, change a
/// curated graph only on its proposal branches, and never merge.
#[tokio::test]
async fn c18_a30_agent_template() {
    let h = |pw: &str| hash_password_with(pw, 8, 1, 1).unwrap();
    let template = crate::auth::cli::agent_template(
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
    let s = build(Fixture {
        extra: format!(
            "{template}\n[[users]]\nname = \"agent-7\"\npassword = \"{a}\"\nroles = [\"agent-7\"]\n\n[[users]]\nname = \"owner\"\npassword = \"{o}\"\ndatasets = {{ org = \"admin\" }}\n",
            a = h("agent-7-pw"),
            o = h("owner-pw"),
        ),
        ..Default::default()
    });
    s.state.attach("org", DbType::Persistent, None).unwrap();
    let app = &s.app;
    let r = post_json(
        app,
        "owner",
        "/$/branches/org",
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
        "/$/merge/org",
        r#"{"source":"proposals.agent-7.fix"}"#,
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::FORBIDDEN,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    let r = get_as(
        app,
        "/$/merge/org?source=proposals.agent-7.fix",
        Some(&agent),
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
        crate::auth::cli::agent_template("bad name", "org", "https://x.example/", &[], None)
            .is_err()
    );
    assert!(
        crate::auth::cli::agent_template(
            "a",
            "org",
            "https://x.example/a/",
            &["https://x.example/*".into()],
            None
        )
        .is_err()
    );
    assert!(
        crate::auth::cli::agent_template("a", "org", "https://x.example/a/", &[], Some("no iri"))
            .is_err()
    );
}

#[tokio::test]
async fn a16_grants_limited_to_branches() {
    let s = build(Fixture {
        extra: users(),
        ..Default::default()
    });
    s.state.attach("br", DbType::Persistent, None).unwrap();
    let app = &s.app;
    // the owner makes dev and other
    for name in ["dev", "other"] {
        let r = post_json(
            app,
            "owner",
            "/$/branches/br",
            &format!(r#"{{"name":"{name}"}}"#),
        )
        .await;
        assert_eq!(
            r.status,
            StatusCode::CREATED,
            "{}",
            String::from_utf8_lossy(&r.body)
        );
    }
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
        "/$/branches/br",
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
    let r = get_as(app, "/$/branches/br", Some(&devs)).await;
    assert_eq!(r.status, StatusCode::OK);
    let names: Vec<String> = r.json()["branches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["name"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(names, ["dev", "dev2"]);
    // so does the commit graph, which draws only those branches
    let r = get_as(app, "/$/commit-graph/br", Some(&devs)).await;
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
    let r = get_as(app, "/$/commit-graph/br?branches=other", Some(&devs)).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let r = get_as(app, "/$/commit-graph/br?branches=main", Some(&devs)).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    // a merge into main needs write on main
    let r = post_json(app, "devs", "/$/merge/br", r#"{"source":"dev"}"#).await;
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
        "/$/merge/br",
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
        "/$/branches/br/dev",
        &[
            ("authorization", &devs),
            ("content-type", "application/json"),
        ],
        r#"{"protected":true}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);

    // a grant limited to some graphs can neither create branches nor merge
    let r = post_json(app, "graphy", "/$/branches/br", r#"{"name":"g1"}"#).await;
    assert_eq!(
        r.status,
        StatusCode::FORBIDDEN,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    let r = post_json(app, "graphy", "/$/merge/br", r#"{"source":"dev"}"#).await;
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
        "/$/branches/br/other",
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
        "/$/branches/br/other",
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
        "/$/branches/br/other",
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
    let h = |pw: &str| hash_password_with(pw, 8, 1, 1).unwrap();
    let extra = format!(
        r#"{}
[[users]]
name = "keeper"
password = "{}"
[[users.grants]]
dataset = "br"
level = "admin"
branches = ["dev*"]
"#,
        users(),
        h("keeper-pw"),
    );
    let s = build(Fixture {
        extra,
        ..Default::default()
    });
    s.state.attach("br", DbType::Persistent, None).unwrap();
    let app = &s.app;
    for name in ["dev", "other"] {
        let r = post_json(
            app,
            "owner",
            "/$/branches/br",
            &format!(r#"{{"name":"{name}"}}"#),
        )
        .await;
        assert_eq!(r.status, StatusCode::CREATED);
    }
    let r = post_json(app, "devs", "/$/branches/br/dev/relink", "").await;
    assert_eq!(
        r.status,
        StatusCode::FORBIDDEN,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    let r = post_json(app, "keeper", "/$/branches/br/other/relink", "").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert_eq!(r.json()["code"], "no-such-branch");
    let r = post_json(app, "graphy", "/$/branches/br/dev/relink", "").await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    for (user, branch) in [("keeper", "dev"), ("owner", "other")] {
        let r = post_json(app, user, &format!("/$/branches/br/{branch}/relink"), "").await;
        assert_eq!(
            r.status,
            StatusCode::OK,
            "{user} {branch}: {}",
            String::from_utf8_lossy(&r.body)
        );
        assert_eq!(r.json()["branch"], branch);
    }
}

async fn patch_json(app: &Router, user: &str, uri: &str, body: &str) -> R {
    let h = json_call(user);
    let h: Vec<(&str, &str)> = h.iter().map(|(k, v)| (*k, v.as_str())).collect();
    call(app, "PATCH", uri, &h, body).await
}

#[tokio::test]
async fn a28_renames_reverts_and_cherry_picks_follow_branch_grants() {
    let s = build(Fixture {
        extra: users(),
        ..Default::default()
    });
    s.state.attach("br", DbType::Persistent, None).unwrap();
    let app = &s.app;
    for name in ["dev", "dev2"] {
        let r = post_json(
            app,
            "owner",
            "/$/branches/br",
            &format!(r#"{{"name":"{name}"}}"#),
        )
        .await;
        assert_eq!(r.status, StatusCode::CREATED);
    }
    let devs = b("devs");
    let r = update_as(app, "br@dev", &devs, INSERT).await;
    assert_eq!(r.status, StatusCode::OK);
    // devs may revert and cherry-pick on its branches, not on main
    let r = post_json(app, "devs", "/$/revert/br?branch=dev&commit=1", "").await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    let r = post_json(app, "devs", "/$/revert/br?commit=1", "").await;
    assert_eq!(
        r.status,
        StatusCode::FORBIDDEN,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    let r = post_json(
        app,
        "devs",
        "/$/cherry-pick/br?source=dev&commit=1&branch=dev2",
        "",
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    let r = post_json(app, "devs", "/$/cherry-pick/br?source=dev&commit=1", "").await;
    assert_eq!(
        r.status,
        StatusCode::FORBIDDEN,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    // devs may rename within its grant, and no grant changes what it covers
    let r = patch_json(app, "devs", "/$/branches/br/dev2", r#"{"name":"dev3"}"#).await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    assert_eq!(r.json()["name"], "dev3");
    assert_eq!(r.json()["grantsChanged"], 0);
    // not out of it
    let r = patch_json(app, "devs", "/$/branches/br/dev3", r#"{"name":"other"}"#).await;
    assert_eq!(
        r.status,
        StatusCode::FORBIDDEN,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    // the owner may, and is told that devs' grant no longer covers the branch
    let r = patch_json(app, "owner", "/$/branches/br/dev", r#"{"name":"feature"}"#).await;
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
    let r = get_as(app, "/$/branches/br", Some(auth)).await;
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
        let r = get_as(app, &format!("/$/branches/br/{name}"), Some(auth)).await;
        assert_eq!(r.status, StatusCode::OK, "{name}");
        infos.push(without_sizes(r.json()));
    }
    (infos, head(st, "br"))
}

/// A read-only server refuses every branch mutation as it refuses an update, whoever
/// asks, and changes no branch, head or setting.
#[tokio::test]
async fn read_only_servers_refuse_branch_mutations() {
    let mut s = build(Fixture {
        extra: users(),
        ..Default::default()
    });
    s.state.attach("br", DbType::Persistent, None).unwrap();
    for name in ["dev", "dev2"] {
        let r = post_json(
            &s.app,
            "owner",
            "/$/branches/br",
            &format!(r#"{{"name":"{name}"}}"#),
        )
        .await;
        assert_eq!(r.status, StatusCode::CREATED);
    }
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
    assert_eq!(r.status, StatusCode::FORBIDDEN);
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
            "/$/branches/br",
            json("owner"),
            r#"{"name":"dev3"}"#,
        ),
        (
            "POST",
            "/$/branches/br",
            json("devs"),
            r#"{"name":"dev4","from":"dev"}"#,
        ),
        (
            "PATCH",
            "/$/branches/br",
            json("owner"),
            r#"{"exemptPredicates":["urn:p"]}"#,
        ),
        (
            "PATCH",
            "/$/branches/br/dev",
            json("devs"),
            r#"{"note":"changed"}"#,
        ),
        (
            "PATCH",
            "/$/branches/br/dev",
            json("owner"),
            r#"{"protected":true}"#,
        ),
        (
            "PATCH",
            "/$/branches/br/dev2",
            json("devs"),
            r#"{"name":"dev5"}"#,
        ),
        ("DELETE", "/$/branches/br/dev2", json("devs"), ""),
        (
            "DELETE",
            "/$/branches/br/dev?reparent=true",
            json("devs"),
            "",
        ),
        ("DELETE", "/$/branches/br/dev?force=true", json("owner"), ""),
        ("POST", "/$/merge/br", json("owner"), r#"{"source":"dev"}"#),
        ("POST", "/$/merge/br", async_merge, r#"{"source":"dev"}"#),
        (
            "POST",
            "/$/merge/br",
            json("devs"),
            r#"{"source":"dev","target":"dev2"}"#,
        ),
        (
            "POST",
            "/$/merge/br",
            json("owner"),
            r#"{"source":"dev","squash":true}"#,
        ),
        (
            "POST",
            "/$/merge/br",
            json("owner"),
            r#"{"source":"dev","ff":"replay"}"#,
        ),
        (
            "POST",
            "/$/merge/br",
            json("owner"),
            r#"{"source":"dev","dryRun":true}"#,
        ),
        ("POST", "/$/revert/br?branch=dev&commit=1", json("devs"), ""),
        (
            "POST",
            "/$/cherry-pick/br?source=dev&commit=1&branch=dev2",
            json("devs"),
            "",
        ),
        ("POST", "/$/branches/br/dev/relink", json("owner"), ""),
    ];
    for (method, uri, headers, body) in &cases {
        let h: Vec<(&str, &str)> = headers
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let r = call(app, method, uri, &h, body).await;
        assert_eq!(
            r.status,
            StatusCode::FORBIDDEN,
            "{method} {uri} {body}: {}",
            String::from_utf8_lossy(&r.body)
        );
        assert_eq!(shape(r.json()), refusal, "{method} {uri} {body}");
    }
    assert_eq!(branch_state(app, &s.state, &owner).await, before);
    // reads and previews still work
    let r = get_as(app, "/$/merge/br?source=dev", Some(&owner)).await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
}

#[tokio::test]
async fn authoring_consult_hidden_branch_uuid_is_not_an_oracle() {
    let extra = format!(
        "{}\n[[users]]\nname = \"info-only\"\npassword = \"{}\"\n[[users.grants]]\ndataset = \"br\"\nlevel = \"read\"\nendpoints = [\"info\"]\n",
        users(),
        hash_password_with("info-only-pw", 8, 1, 1).unwrap()
    );
    let s = build(Fixture {
        extra,
        ..Default::default()
    });
    s.state.attach("br", DbType::Persistent, None).unwrap();
    for name in ["dev", "hidden"] {
        let r = post_json(
            &s.app,
            "owner",
            "/$/branches/br",
            &format!(r#"{{"name":"{name}"}}"#),
        )
        .await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    }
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
    use crate::auth::{Access, Grants, Kind, Level, Principal, Restricted, Scheme};
    use axum::{Extension, middleware};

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
        crate::settings::http::routes()
            .with_state(s.state.clone())
            .layer(Extension(p))
            .layer(middleware::from_fn_with_state(
                s.state.clone(),
                crate::http::branches::select,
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
                "/$/settings/br/index?branch=work"
            } else {
                "/$/settings/br/index"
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
        "/$/settings/br/index?branch=work",
        &headers,
        r#"{"patterns":false}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["effective"]["patterns"], false);
}

async fn put_json(app: &Router, user: &str, uri: &str, body: &str) -> R {
    let h = json_call(user);
    let h: Vec<(&str, &str)> = h.iter().map(|(k, v)| (*k, v.as_str())).collect();
    call(app, "PUT", uri, &h, body).await
}

/// C31 (item 1136): a protected branch that requires a gate suite refuses a failing
/// merge with each failed check, only an administrator requires suites or overrides the
/// gate, the override is bound to both heads, and the run record keeps who overrode.
#[tokio::test]
async fn required_gate_suites_refuse_failing_merges_and_overrides_need_admin() {
    const SUITE: &str = "urn:example:release";
    const CHECK: &str = "urn:example:release#no-bad";
    let h = |pw: &str| hash_password_with(pw, 8, 1, 1).unwrap();
    let extra = format!(
        r#"{}
[[users]]
name = "writer"
password = "{}"
datasets = {{ br = "write" }}
"#,
        users(),
        h("writer-pw"),
    );
    let s = build(Fixture {
        extra,
        ..Default::default()
    });
    s.state.attach("br", DbType::Persistent, None).unwrap();
    let app = &s.app;
    let owner = b("owner");
    let r = update_as(
        app,
        "br",
        &owner,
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
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    let suites = format!(r#"{{"suites":["{SUITE}"]}}"#);
    // requiring suites needs a protected branch, and admin
    let r = put_json(app, "owner", "/$/gate/br/main", &suites).await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert_eq!(r.json()["code"], "branch-not-protected");
    let r = patch_json(app, "owner", "/$/branches/br/main", r#"{"protected":true}"#).await;
    assert_eq!(r.status, StatusCode::OK);
    let r = put_json(app, "writer", "/$/gate/br/main", &suites).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = put_json(app, "owner", "/$/gate/br/main", &suites).await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    assert_eq!(r.json()["suites"][0]["state"], "current");
    let r = get_as(app, "/$/gate/br/main", Some(&b("writer"))).await;
    assert_eq!(r.json()["suites"][0]["suite"], SUITE);
    // a failing merge
    let r = post_json(app, "owner", "/$/branches/br", r#"{"name":"dev"}"#).await;
    assert_eq!(r.status, StatusCode::CREATED);
    let r = update_as(app, "br@dev", &owner, "INSERT DATA { <urn:x> a <urn:Bad> }").await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    let r = post_json(app, "writer", "/$/merge/br", r#"{"source":"dev"}"#).await;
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
        "/$/merge/br",
        r#"{"source":"dev","dryRun":true}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(r.json()["code"], "gate-failed");
    // an override applies to merges only
    let r = post_json(
        app,
        "owner",
        "/$/revert/br?branch=main&commit=1",
        r#"{"gateOverride":{"reason":"x","checks":[]}}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    // overrides: admin, bound to both heads
    let head = |name: &'static str| async move {
        get_as(app, &format!("/$/branches/br/{name}"), Some(&b("owner")))
            .await
            .json()["head"]
            .as_u64()
            .unwrap()
    };
    let (src, tgt) = (head("dev").await, head("main").await);
    // the refusal names both branches as the override must
    let refused = post_json(app, "owner", "/$/merge/br", r#"{"source":"dev"}"#).await;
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
    let r = post_json(app, "writer", "/$/merge/br", &bound).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let unbound = format!(
        r#"{{"source":"dev","gateOverride":{{"reason":"known exception","checks":["{CHECK}"]}}}}"#
    );
    let r = post_json(app, "owner", "/$/merge/br", &unbound).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(r.json()["code"], "invalid-merge");
    let r = post_json(app, "owner", "/$/merge/br", &bound).await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    assert_eq!(r.json()["gate"]["passed"], false);
    assert_eq!(r.json()["gate"]["overridden"]["principal"], "user:owner");
    // the run record
    let r = get_as(app, "/$/gate/br/main/runs", Some(&b("writer"))).await;
    assert_eq!(r.status, StatusCode::OK);
    let runs = r.json()["runs"].clone();
    assert_eq!(runs.as_array().unwrap().len(), 1);
    assert_eq!(runs[0]["suite"], SUITE);
    assert_eq!(runs[0]["stale"], false);
    assert_eq!(runs[0]["overridden"]["reason"], "known exception");
    // a branch forked from main inherits main's records but lists none of its own
    let r = post_json(app, "owner", "/$/branches/br", r#"{"name":"dev2"}"#).await;
    assert_eq!(r.status, StatusCode::CREATED);
    let r = get_as(app, "/$/gate/br/dev2/runs", Some(&b("owner"))).await;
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
        "/$/branches/br/main",
        r#"{"protected":false}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert_eq!(r.json()["code"], "gate-suites-required");
}

/// The `sparkles::audit` records written while the guard is held, as JSON.
fn gate_audit(buf: &Buf) -> Vec<J> {
    String::from_utf8(buf.0.lock().clone())
        .unwrap()
        .lines()
        .filter_map(|l| serde_json::from_str::<J>(l).ok())
        .filter(|j| j["target"] == "sparkles::audit")
        .map(|j| j["fields"].clone())
        .filter(|f| f["event"] == "gate_override" || f["event"] == "gate_override_refused")
        .collect()
}

/// The head of branch `name` of `br`.
async fn gate_head(app: &Router, name: &str) -> u64 {
    get_as(app, &format!("/$/branches/br/{name}"), Some(&b("owner")))
        .await
        .json()["head"]
        .as_u64()
        .unwrap()
}

/// The id of branch `name` of `br`.
async fn gate_branch_id(app: &Router, name: &str) -> String {
    get_as(app, &format!("/$/branches/br/{name}"), Some(&b("owner")))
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
async fn merge_task(app: &Router, st: &AppState, body: &str) -> crate::state::Task {
    let h = json_call("owner");
    let mut h: Vec<(&str, &str)> = h.iter().map(|(k, v)| (*k, v.as_str())).collect();
    h.push(("prefer", "respond-async"));
    let r = call(app, "POST", "/$/merge/br", &h, body).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    wait_task(st, r.json()["id"].as_str().unwrap()).await
}

/// C31 (item 1136): an accepted gate override writes one `gate_override` audit event
/// whether the merge answers at once or runs as a task, and an override that does not
/// merge writes `gate_override_refused` with the refusal's code: a caller without
/// `admin`, an override that does not cover the verdict, on both paths.
#[tokio::test]
async fn gate_overrides_are_audited_on_both_merge_paths_and_when_refused() {
    const SUITE: &str = "urn:example:release";
    const CHECK: &str = "urn:example:release#no-bad";
    let h = |pw: &str| hash_password_with(pw, 8, 1, 1).unwrap();
    let extra = format!(
        r#"{}
[[users]]
name = "writer"
password = "{}"
datasets = {{ br = "write" }}
"#,
        users(),
        h("writer-pw"),
    );
    let s = build(Fixture {
        extra,
        ..Default::default()
    });
    s.state.attach("br", DbType::Persistent, None).unwrap();
    let app = &s.app;
    let owner = b("owner");
    let r = update_as(
        app,
        "br",
        &owner,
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
    let r = patch_json(app, "owner", "/$/branches/br/main", r#"{"protected":true}"#).await;
    assert_eq!(r.status, StatusCode::OK);
    let r = put_json(
        app,
        "owner",
        "/$/gate/br/main",
        &format!(r#"{{"suites":["{SUITE}"]}}"#),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = post_json(app, "owner", "/$/branches/br", r#"{"name":"dev"}"#).await;
    assert_eq!(r.status, StatusCode::CREATED);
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
    let r = post_json(app, "writer", "/$/merge/br", &override_body(app, all).await).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let events = gate_audit(&buf);
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0]["event"], "gate_override_refused");
    assert_eq!(events[0]["principal"], "user:writer");
    assert_eq!(events[0]["code"], "forbidden");
    assert_eq!(events[0]["target_branch"], "main");
    // a caller refused by the merge's own access check, before the admin check
    let r = post_json(app, "graphy", "/$/merge/br", &override_body(app, all).await).await;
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
    let events: Vec<J> = events.into_iter().skip(1).collect();
    let skipped = |all: Vec<J>| -> Vec<J> { all.into_iter().skip(1).collect() };
    assert_eq!(events.len(), 1);
    // an override that does not cover the verdict, answered at once and as a task
    let r = post_json(
        app,
        "owner",
        "/$/merge/br",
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
    let r = post_json(app, "owner", "/$/merge/br", &override_body(app, all).await).await;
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
    let h = |pw: &str| hash_password_with(pw, 8, 1, 1).unwrap();
    let extra = format!(
        r#"{}
[[users]]
name = "mainreader"
password = "{}"
[[users.grants]]
dataset = "br"
level = "read"
branches = ["main"]
"#,
        users(),
        h("mainreader-pw"),
    );
    let s = build(Fixture {
        extra,
        ..Default::default()
    });
    s.state.attach("br", DbType::Persistent, None).unwrap();
    let app = &s.app;
    let owner = b("owner");
    let r = update_as(app, "br", &owner, "INSERT DATA { <urn:a> <urn:p> <urn:o> }").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    for name in ["dev", "devtarget"] {
        let r = post_json(
            app,
            "owner",
            "/$/branches/br",
            &format!(r#"{{"name":"{name}"}}"#),
        )
        .await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    }
    let r = update_as(
        app,
        "br@dev",
        &owner,
        "INSERT DATA { <urn:secret> <urn:p> <urn:o> }",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let hs = json_call("owner");
    let mut hs: Vec<(&str, &str)> = hs.iter().map(|(k, v)| (*k, v.as_str())).collect();
    hs.push(("prefer", "respond-async"));
    let r = call(
        app,
        "POST",
        "/$/merge/br",
        &hs,
        r#"{"source":"dev","target":"devtarget"}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    let id = r.json()["id"].as_str().unwrap().to_string();
    let task = wait_task(&s.state, &id).await;
    assert_ne!(task.state, "failed", "{task:?}");
    let uri = format!("/$/tasks/{id}");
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
    let h = |pw: &str| hash_password_with(pw, 8, 1, 1).unwrap();
    let extra = format!(
        r#"{}
[[users]]
name = "devreader"
password = "{}"
[[users.grants]]
dataset = "br"
level = "read"
branches = ["dev", "devtarget"]
"#,
        users(),
        h("devreader-pw"),
    );
    let s = build(Fixture {
        extra,
        ..Default::default()
    });
    s.state.attach("br", DbType::Persistent, None).unwrap();
    let app = &s.app;
    let owner = b("owner");
    let r = update_as(app, "br", &owner, "INSERT DATA { <urn:a> <urn:p> <urn:o> }").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    for name in ["dev", "devtarget"] {
        let r = post_json(
            app,
            "owner",
            "/$/branches/br",
            &format!(r#"{{"name":"{name}"}}"#),
        )
        .await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    }
    let r = update_as(
        app,
        "br@dev",
        &owner,
        "INSERT DATA { <urn:secret> <urn:p> <urn:o> }",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let hs = json_call("owner");
    let mut hs: Vec<(&str, &str)> = hs.iter().map(|(k, v)| (*k, v.as_str())).collect();
    hs.push(("prefer", "respond-async"));
    let r = call(
        app,
        "POST",
        "/$/merge/br",
        &hs,
        r#"{"source":"dev","target":"devtarget"}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    let id = r.json()["id"].as_str().unwrap().to_string();
    let task = wait_task(&s.state, &id).await;
    assert_ne!(task.state, "failed", "{task:?}");
    let uri = format!("/$/tasks/{id}");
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
    const SUITE: &str = "urn:example:release";
    const CHECK: &str = "urn:example:release#no-bad";
    let s = build(Fixture {
        extra: users(),
        ..Default::default()
    });
    s.state.attach("br", DbType::Persistent, None).unwrap();
    let app = &s.app;
    let owner = b("owner");
    let r = update_as(
        app,
        "br",
        &owner,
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
    let r = patch_json(app, "owner", "/$/branches/br/main", r#"{"protected":true}"#).await;
    assert_eq!(r.status, StatusCode::OK);
    let r = put_json(
        app,
        "owner",
        "/$/gate/br/main",
        &format!(r#"{{"suites":["{SUITE}"]}}"#),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = post_json(app, "owner", "/$/branches/br", r#"{"name":"dev"}"#).await;
    assert_eq!(r.status, StatusCode::CREATED);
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
        "/$/merge/br",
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
    let r = post_json(app, "owner", "/$/merge/br", &body.to_string()).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["merge"]["gate"]["passed"], false, "{}", r.text());
    assert_eq!(
        r.json()["merge"]["gate"]["overridden"]["principal"],
        "user:owner"
    );
    assert_eq!(gate_head(app, "main").await, before, "a dry run merged");
}

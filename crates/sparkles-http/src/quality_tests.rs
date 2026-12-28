//! The quality record over HTTP: `/api/v1/datasets/{ds}/validation/timeline`, `/results`, `/backfill`
//! and `/introduced`.

use super::validation_tests::{Resp, SHAPES, enable, req, send, server, update};
use super::*;

const MIN_COUNT: &str = "http://www.w3.org/ns/shacl#MinCountConstraintComponent";
const SHAPE: &str = "http://ex.org/PersonShape";
const NAME: &str = "http://ex.org/name";

async fn get(app: &Router, uri: &str) -> Resp {
    send(app, req("GET", uri, "", "")).await
}

async fn post(app: &Router, uri: &str, body: J) -> Resp {
    send(app, req("POST", uri, "application/json", &body.to_string())).await
}

async fn ok(app: &Router, uri: &str) -> J {
    let r = get(app, uri).await;
    assert_eq!(r.status, StatusCode::OK, "{uri}: {}", r.text());
    r.json()
}

async fn write(app: &Router, u: &str) {
    let r = update(app, u).await;
    assert!(r.status.is_success(), "{u}: {}", r.text());
}

fn error(r: Resp, status: StatusCode, code: &str) {
    assert_eq!((r.status, &r.json()["code"]), (status, &json!(code)));
}

/// Wait for the task a response started, and return its detail.
async fn finished(app: &Router, r: Resp) -> J {
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    let id = r.json()["id"].as_str().unwrap().to_string();
    for _ in 0..600 {
        let t = ok(app, &format!("/api/v1/server/tasks/{id}")).await;
        if t["finishedAt"].is_string() {
            assert_eq!(t["state"], "done", "{t}");
            return t["detail"].clone();
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("task {id} did not finish");
}

/// A1 to A3: groups, counts and the introducing commit of each result.
#[tokio::test]
async fn the_timeline_and_the_results_follow_each_write() {
    let (_d, _st, app) = server(false);
    enable(&app, "warn").await;
    write(&app, "INSERT DATA { ex:a a ex:Person . ex:b a ex:Person }").await;
    write(&app, "INSERT DATA { ex:c a ex:Person ; ex:name 'C' }").await;
    write(&app, "INSERT DATA { ex:a ex:name 'A' }").await;
    write(&app, "INSERT DATA { ex:d a ex:Person }").await;

    let t = ok(&app, "/api/v1/datasets/v/validation/timeline?keys=true").await;
    assert_eq!(
        (&t["language"], &t["current"]),
        (&json!("shacl"), &json!(true))
    );
    let head = t["head"].as_u64().unwrap();
    assert_eq!(
        t["groups"],
        json!([{ "shape": SHAPE, "component": MIN_COUNT, "path": NAME }])
    );
    let entries = t["entries"].as_array().unwrap();
    let counts: Vec<_> = entries[entries.len() - 4..]
        .iter()
        .map(|e| {
            (
                e["commit"].as_u64().unwrap() + 3 - head,
                e["introducedCount"].as_u64().unwrap(),
                e["resolvedCount"].as_u64().unwrap(),
                e["bySeverity"]["violation"].as_u64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        counts,
        [(0, 2, 0, 2), (1, 0, 0, 2), (2, 0, 1, 1), (3, 1, 0, 2)]
    );
    let last = entries.last().unwrap();
    assert!(
        last["time"].is_string() && last["kind"].is_string(),
        "{last}"
    );
    // a range and a limit
    let t = ok(
        &app,
        &format!(
            "/api/v1/datasets/v/validation/timeline?from={}&limit=2",
            head - 3
        ),
    )
    .await;
    assert_eq!(
        (t["entries"].as_array().unwrap().len(), &t["more"]),
        (2, &json!(true))
    );
    assert_eq!(t["entries"][1]["commit"], head);

    let r = ok(&app, "/api/v1/datasets/v/validation/results").await;
    assert_eq!(
        (&r["commit"], &r["conforms"]),
        (&json!(head), &json!(false))
    );
    let g = &r["groups"][0];
    assert_eq!(
        (&g["shape"], &g["count"], &g["older"]),
        (&json!(SHAPE), &json!(2), &json!(0))
    );
    let by: Vec<_> = g["introducedIn"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| (c["commit"].as_u64().unwrap(), c["count"].as_u64().unwrap()))
        .collect();
    assert_eq!(by, [(head, 1), (head - 3, 1)]);
    assert!(r.get("results").is_none());
    // an earlier commit
    let r = ok(
        &app,
        &format!("/api/v1/datasets/v/validation/results?at={}", head - 2),
    )
    .await;
    assert_eq!(r["groups"][0]["count"], 2);
    // one group's results
    let r = ok(
        &app,
        &format!("/api/v1/datasets/v/validation/results?shape={SHAPE}&path={NAME}&limit=1"),
    )
    .await;
    assert_eq!(
        (&r["total"], r["results"].as_array().unwrap().len()),
        (&json!(2), 1)
    );
}

/// Roadmap item 120: the results of nodes on a canvas come from the record.
#[tokio::test]
async fn focus_nodes_are_answered_from_the_record() {
    let (_d, _st, app) = server(false);
    enable(&app, "warn").await;
    write(
        &app,
        "INSERT DATA { ex:a a ex:Person . ex:b a ex:Person ; ex:name 'B' }",
    )
    .await;
    let form = "focus=http%3A%2F%2Fex.org%2Fa&focus=http%3A%2F%2Fex.org%2Fb";
    let ct = "application/x-www-form-urlencoded";
    let r = send(
        &app,
        req("POST", "/api/v1/datasets/v/validation/results", ct, form),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = r.json();
    assert_eq!(r["total"], 1);
    let result = &r["results"][0]["result"];
    // the same result as the report's
    let report = send(
        &app,
        req("POST", "/v/shacl?format=json", "text/turtle", SHAPES),
    )
    .await
    .json();
    for k in [
        "focusNode",
        "resultPath",
        "sourceConstraintComponent",
        "resultSeverity",
    ] {
        assert_eq!(result[k], report["results"][0][k], "{k}: {report}");
    }
    let many = "focus=http%3A%2F%2Fex.org%2Fa&".repeat(1001);
    let r = send(
        &app,
        req("POST", "/api/v1/datasets/v/validation/results", ct, &many),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
}

/// A5 and the errors of a dataset without a record.
#[tokio::test]
async fn gaps_and_missing_records() {
    let (_d, _st, app) = server(true);
    let none = "no-validation-record";
    let r = get(&app, "/api/v1/datasets/v/validation/timeline").await;
    error(r, StatusCode::NOT_FOUND, none);
    enable(&app, "warn").await;
    write(&app, "INSERT DATA { ex:a a ex:Person }").await;
    let r = send(
        &app,
        req(
            "POST",
            "/v/update?validate=false",
            "application/sparql-update",
            "INSERT DATA { <http://ex.org/b> a <http://ex.org/Person> }",
        ),
    )
    .await;
    assert!(r.status.is_success(), "{}", r.text());
    let t = ok(&app, "/api/v1/datasets/v/validation/timeline").await;
    let last = t["entries"].as_array().unwrap().last().unwrap().clone();
    assert_eq!(
        (&last["gap"], &t["current"]),
        (&json!("bypassed"), &json!(false))
    );
    let r = get(&app, "/api/v1/datasets/v/validation/results").await;
    error(r, StatusCode::NOT_FOUND, "not-recorded");
    write(&app, "INSERT DATA { ex:c a ex:Person }").await;
    let t = ok(&app, "/api/v1/datasets/v/validation/timeline").await;
    let last = t["entries"].as_array().unwrap().last().unwrap().clone();
    assert_eq!(last["introducedCount"], 2);
    assert_eq!(
        last["base"].as_u64().unwrap() + 2,
        last["commit"].as_u64().unwrap()
    );
    // either of the two commits since the last validated one can have introduced them
    assert_eq!(last["after"], last["base"]);
    let r = ok(
        &app,
        &format!("/api/v1/datasets/v/validation/results?shape={SHAPE}"),
    )
    .await;
    let latest = &r["groups"][0]["introducedIn"][0];
    assert_eq!(
        (&latest["commit"], &latest["after"], &latest["count"]),
        (&last["commit"], &last["base"], &json!(2))
    );
    let uncertain = r["results"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["introducedIn"] == last["commit"])
        .unwrap();
    assert_eq!(uncertain["introducedAfter"], last["base"]);
    let keys = json!({ "keys": [uncertain["key"]] });
    let r = post(&app, "/api/v1/datasets/v/validation/introduced", keys)
        .await
        .json();
    assert_eq!(
        (&r["results"][0]["exact"], &r["results"][0]["after"]),
        (&json!(false), &last["base"]),
        "{r}"
    );
    for bad in [
        "from=5&to=1",
        "limit=0",
        "limit=10001",
        "keys=true&limit=1001",
        "language=owl",
    ] {
        let r = get(
            &app,
            &format!("/api/v1/datasets/v/validation/timeline?{bad}"),
        )
        .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{bad}");
    }
    // the record can be turned off
    let c = json!({ "mode": "warn", "shapes": { "inline": SHAPES }, "record": false });
    let r = send(
        &app,
        req(
            "PUT",
            "/api/v1/datasets/v/settings/validation",
            "application/json",
            &c.to_string(),
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = get(&app, "/api/v1/datasets/v/validation/timeline").await;
    error(r, StatusCode::NOT_FOUND, none);
    // and on again: the record starts with the state it is turned on with
    enable(&app, "warn").await;
    let t = ok(&app, "/api/v1/datasets/v/validation/timeline").await;
    assert_eq!(t["entries"].as_array().unwrap().len(), 1, "{t}");
    assert_eq!(t["firstCommit"], t["head"]);
}

/// A6: the commits before the guard are validated by a task and join the record.
#[tokio::test]
async fn a_backfill_validates_earlier_commits() {
    let (_d, st, app) = server(false);
    write(&app, "INSERT DATA { ex:a a ex:Person }").await;
    let first = st.get("v").unwrap().store.head_commit().seq;
    write(&app, "INSERT DATA { ex:b a ex:Person }").await;
    write(&app, "INSERT DATA { ex:a ex:name 'A' }").await;
    enable(&app, "warn").await;
    let r = ok(&app, "/api/v1/datasets/v/validation/results").await;
    assert_eq!(r["groups"][0]["older"], 1);
    let r = post(
        &app,
        "/api/v1/datasets/v/validation/backfill",
        json!({ "every": 0 }),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);

    let r = post(&app, "/api/v1/datasets/v/validation/backfill", json!({})).await;
    let detail = finished(&app, r).await;
    assert_eq!(detail["to"], first + 1);
    let t = ok(&app, "/api/v1/datasets/v/validation/timeline").await;
    assert_eq!(t["firstCommit"], 0);
    assert_eq!(t["recordedFrom"], first + 2);
    let of = |c: u64| {
        t["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["commit"] == c)
            .unwrap_or_else(|| panic!("no commit {c}: {t}"))
            .clone()
    };
    assert_eq!(of(first)["backfilled"], true);
    assert_eq!(of(first + 1)["introducedCount"], 1);
    assert_eq!(of(first + 1)["bySeverity"]["violation"], 2);
    // the head's result has its introducing commit now
    let r = ok(&app, "/api/v1/datasets/v/validation/results").await;
    assert_eq!(r["groups"][0]["older"], 0, "{r}");
    assert_eq!(r["groups"][0]["introducedIn"][0]["commit"], first + 1);
}

/// A7: a search names the introducing commit of a result older than the record.
#[tokio::test]
async fn a_search_finds_the_introducing_commit() {
    let (_d, st, app) = server(false);
    for i in 0..9 {
        write(&app, &format!("INSERT DATA {{ ex:x{i} ex:p {i} }}")).await;
    }
    write(&app, "INSERT DATA { ex:a a ex:Person }").await;
    let commit = st.get("v").unwrap().store.head_commit().seq;
    for i in 10..15 {
        write(&app, &format!("INSERT DATA {{ ex:x{i} ex:p {i} }}")).await;
    }
    enable(&app, "warn").await;
    write(&app, "INSERT DATA { ex:b a ex:Person }").await;
    let group = json!({ "shape": SHAPE, "component": MIN_COUNT, "path": NAME });
    let r = post(
        &app,
        "/api/v1/datasets/v/validation/introduced",
        json!({ "group": group }),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = r.json();
    let one = &r["results"][0];
    assert_eq!(r["results"].as_array().unwrap().len(), 1);
    assert_eq!(
        (&one["commit"], &one["exact"], &one["source"]),
        (&json!(commit), &json!(true), &json!("search"))
    );
    assert!(r["validations"].as_u64().unwrap() <= 5, "{r}");
    // by key, and one that the record already names
    let all = ok(
        &app,
        &format!("/api/v1/datasets/v/validation/results?shape={SHAPE}"),
    )
    .await;
    let keys: Vec<&J> = all["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| &r["key"])
        .collect();
    let r = post(
        &app,
        "/api/v1/datasets/v/validation/introduced",
        json!({ "keys": keys }),
    )
    .await
    .json();
    assert_eq!(
        (&r["results"][0]["source"], &r["results"][1]["source"]),
        (&json!("search"), &json!("record"))
    );
    for bad in [json!({}), json!({ "keys": [] }), json!({ "keys": ["zz"] })] {
        let r = post(&app, "/api/v1/datasets/v/validation/introduced", bad).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST);
    }
}

/// Combined validation keeps a record for each language.
#[cfg(feature = "shex")]
#[tokio::test]
async fn combined_validation_has_a_record_for_each_language() {
    let (_d, _st, app) = server(false);
    let c = json!({ "format": 4, "guards": [
        { "language": "shacl", "mode": "warn", "shapes": { "inline": SHAPES } },
        { "language": "shex", "mode": "warn",
          "schema": { "inline": "PREFIX ex: <http://ex.org/>\nex:S { ex:name [1] }" },
          "shapeMap": "{FOCUS a <http://ex.org/Person>}@<http://ex.org/S>" },
    ]});
    let r = send(
        &app,
        req(
            "PUT",
            "/api/v1/datasets/v/settings/validation",
            "application/json",
            &c.to_string(),
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    write(&app, "INSERT DATA { ex:a a ex:Person }").await;
    for (language, shape) in [("shacl", SHAPE), ("shex", "http://ex.org/S")] {
        let r = ok(
            &app,
            &format!("/api/v1/datasets/v/validation/results?language={language}"),
        )
        .await;
        assert_eq!(
            (&r["language"], &r["groups"][0]["shape"]),
            (&json!(language), &json!(shape)),
            "{r}"
        );
        assert_eq!(r["groups"][0]["introducedIn"][0]["commit"], r["head"]);
    }
}

/// A branch starts with the record of its upstream and continues it on its own.
#[tokio::test]
async fn a_branch_continues_the_record_of_its_upstream() {
    let (_d, _st, app) = server(false);
    enable(&app, "warn").await;
    write(&app, "INSERT DATA { ex:a a ex:Person }").await;
    let r = post(
        &app,
        "/api/v1/datasets/v/branches",
        json!({ "name": "dev" }),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let u = "INSERT DATA { <http://ex.org/b> a <http://ex.org/Person> }";
    let r = send(
        &app,
        req("POST", "/v@dev/update", "application/sparql-update", u),
    )
    .await;
    assert!(r.status.is_success(), "{}", r.text());
    let main = ok(&app, "/api/v1/datasets/v/validation/results").await;
    let dev = ok(&app, "/api/v1/datasets/v/validation/results?branch=dev").await;
    assert_eq!(main["groups"][0]["count"], 1);
    let by: Vec<_> = dev["groups"][0]["introducedIn"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["commit"].as_u64().unwrap())
        .collect();
    let head = main["head"].as_u64().unwrap();
    assert_eq!(by, [dev["head"].as_u64().unwrap(), head], "{dev}");
    let t = ok(&app, "/api/v1/datasets/v/validation/timeline?branch=dev").await;
    assert!(
        t["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["commit"] == head)
    );
}

/// A backfill that skips commits says between which ones a result was introduced.
#[tokio::test]
async fn a_sampled_backfill_names_a_range_of_commits() {
    let (_d, st, app) = server(false);
    for n in ["a", "b", "c", "d"] {
        write(&app, &format!("INSERT DATA {{ ex:{n} a ex:Person }}")).await;
    }
    let last = st.get("v").unwrap().store.head_commit().seq;
    write(&app, "INSERT DATA { ex:a ex:name 'A' }").await;
    enable(&app, "warn").await;
    let body = json!({ "from": last - 2, "to": last, "every": 2 });
    let r = post(&app, "/api/v1/datasets/v/validation/backfill", body).await;
    let detail = finished(&app, r).await;
    assert_eq!(
        (&detail["from"], &detail["to"], &detail["validated"]),
        (&json!(last - 2), &json!(last), &json!(2))
    );
    let t = ok(&app, "/api/v1/datasets/v/validation/timeline").await;
    let e = &t["entries"][1];
    assert_eq!(
        (&e["commit"], &e["after"], &e["introducedCount"]),
        (&json!(last), &json!(last - 2), &json!(2)),
        "{t}"
    );
    // the first commit is that of the backfill, whatever the range
    let t = ok(&app, "/api/v1/datasets/v/validation/timeline?to=0").await;
    assert_eq!(t["firstCommit"], last - 2);
    let r = ok(&app, "/api/v1/datasets/v/validation/results").await;
    let by = &r["groups"][0]["introducedIn"][0];
    assert_eq!(
        (&by["commit"], &by["after"], &by["count"]),
        (&json!(last), &json!(last - 2), &json!(2)),
        "{r}"
    );
}

/// A branch from an earlier commit has no result of a later commit of its upstream.
#[tokio::test]
async fn a_branch_from_an_earlier_commit_ends_its_record_there() {
    let (_d, st, app) = server(false);
    for n in ["a", "b", "c"] {
        write(&app, &format!("INSERT DATA {{ ex:{n} a ex:Person }}")).await;
    }
    let head = st.get("v").unwrap().store.head_commit().seq;
    write(&app, "INSERT DATA { ex:d a ex:Person }").await;
    enable(&app, "warn").await;
    let r = post(&app, "/api/v1/datasets/v/validation/backfill", json!({})).await;
    finished(&app, r).await;
    let body = json!({ "name": "old", "at": format!("commit:{}", head - 1) });
    let r = post(&app, "/api/v1/datasets/v/branches", body).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let results =
        |at: u64| format!("/api/v1/datasets/v/validation/results?branch=old&at=commit:{at}");
    let r = ok(&app, &results(head - 1)).await;
    assert_eq!(r["groups"][0]["count"], 2, "{r}");
    let r = get(&app, &results(head)).await;
    assert_ne!(r.status, StatusCode::OK, "{}", r.text());
    let t = ok(&app, "/api/v1/datasets/v/validation/timeline?branch=old").await;
    let commits: Vec<_> = t["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["commit"].as_u64().unwrap())
        .collect();
    assert_eq!(commits.last(), Some(&(head - 1)), "{t}");
    // its own commit of the same number has its own results
    let u = "INSERT DATA { <http://ex.org/x> <http://ex.org/p> 1 }";
    let r = send(
        &app,
        req("POST", "/v@old/update", "application/sparql-update", u),
    )
    .await;
    assert!(r.status.is_success(), "{}", r.text());
    let r = ok(&app, "/api/v1/datasets/v/validation/results?branch=old").await;
    assert_eq!(
        (&r["head"], &r["groups"][0]["count"]),
        (&json!(head), &json!(2))
    );
}

/// Another configuration at the same commit is an entry of its own, with a difference.
#[tokio::test]
async fn another_configuration_at_a_commit_has_a_difference() {
    let (_d, _st, app) = server(false);
    enable(&app, "warn").await;
    write(&app, "INSERT DATA { ex:a a ex:Person }").await;
    let more = format!(
        "{SHAPES}\n<{SHAPE}> <http://www.w3.org/ns/shacl#property> [ <http://www.w3.org/ns/shacl#path> <http://ex.org/age> ; <http://www.w3.org/ns/shacl#minCount> 1 ] ."
    );
    let c = json!({ "mode": "warn", "shapes": { "inline": more } });
    let r = send(
        &app,
        req(
            "PUT",
            "/api/v1/datasets/v/settings/validation",
            "application/json",
            &c.to_string(),
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let t = ok(&app, "/api/v1/datasets/v/validation/timeline").await;
    let e = t["entries"].as_array().unwrap();
    let (before, last) = (&e[e.len() - 2], &e[e.len() - 1]);
    assert_eq!(before["commit"], last["commit"]);
    assert_eq!(
        (&last["reconfigured"], &last["base"]),
        (&json!(true), &before["commit"])
    );
    assert_eq!(
        (&last["introducedCount"], &last["resolvedCount"]),
        (&json!(1), &json!(0))
    );
}

/// The timeline tells two configurations at one commit apart, also with equal counts.
#[tokio::test]
async fn each_configuration_has_its_own_revision() {
    let (_d, _st, app) = server(false);
    let mut seen = std::collections::HashSet::new();
    for path in ["name", "age", "name"] {
        let c = json!({ "mode": "warn", "shapes": { "inline": SHAPES.replace("ex:name", &format!("ex:{path}")) } });
        let uri = "/api/v1/datasets/v/settings/validation";
        let r = send(&app, req("PUT", uri, "application/json", &c.to_string())).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        let t = ok(&app, "/api/v1/datasets/v/validation/timeline?limit=1").await;
        assert!(seen.insert(t["revision"].as_str().unwrap().to_string()));
        let again = ok(&app, "/api/v1/datasets/v/validation/timeline?limit=1").await;
        assert_eq!(again["revision"], t["revision"]);
    }
}

/// A crash can lose the line of a new configuration. The results of the one before it are
/// not those of the head then.
#[tokio::test]
async fn results_of_a_superseded_configuration_are_not_those_of_the_head() {
    let (_d, st, app) = server(false);
    enable(&app, "warn").await;
    write(&app, "INSERT DATA { ex:a a ex:Person }").await;
    write(&app, "INSERT DATA { ex:b a ex:Person }").await;
    let r = ok(&app, "/api/v1/datasets/v/validation/results").await;
    let head = r["head"].as_u64().unwrap();
    let guard = st.get("v").unwrap().store.guard().unwrap();
    let log = guard
        .quality(sparkles::guard::GuardLanguage::Shacl)
        .unwrap();
    log.set_expected("another configuration");
    let t = ok(&app, "/api/v1/datasets/v/validation/timeline").await;
    assert_eq!(t["current"], false);
    for uri in [
        "/api/v1/datasets/v/validation/results".to_string(),
        format!("/api/v1/datasets/v/validation/results?at={head}"),
        format!("/api/v1/datasets/v/validation/results?shape={SHAPE}"),
    ] {
        error(get(&app, &uri).await, StatusCode::NOT_FOUND, "not-recorded");
    }
    let body = json!({ "group": { "shape": SHAPE, "component": MIN_COUNT, "path": NAME } });
    let r = post(&app, "/api/v1/datasets/v/validation/introduced", body).await;
    error(r, StatusCode::NOT_FOUND, "not-recorded");
    // an earlier commit has the results of its own configuration
    let r = ok(
        &app,
        &format!("/api/v1/datasets/v/validation/results?at={}", head - 1),
    )
    .await;
    assert_eq!(r["groups"][0]["count"], 1);
    // the next write validates the head and records it
    write(&app, "INSERT DATA { ex:c a ex:Person }").await;
    let r = ok(&app, "/api/v1/datasets/v/validation/results").await;
    assert_eq!(r["groups"][0]["count"], 3);
}

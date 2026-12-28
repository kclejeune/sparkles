//! `sparkles analysis` run as the real binary, against a local database and a server.

use crate::common;
use serde_json::Value as J;
use std::path::Path;

#[track_caller]
fn expect(dir: &Path, args: &[&str], code: i32) -> std::process::Output {
    common::expect_exit(
        common::cli_isolated_in(dir)
            .env_remove("SPARKLES_SERVER")
            .env_remove("SPARKLES_TOKEN")
            .args(args),
        code,
        args,
    )
}

/// Run `analysis` with JSON output against `at`, the flags that choose the dataset.
#[track_caller]
fn analysis(dir: &Path, at: &[&str], args: &[&str]) -> J {
    let args = [&["graph", "analysis"][..], args, at, &["--format", "json"]].concat();
    serde_json::from_slice(&expect(dir, &args, 0).stdout).unwrap()
}

#[test]
fn local_analysis_lifecycle() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    std::fs::write(
        dir.join("data.nq"),
        "<urn:a> <urn:p> \"1\" <urn:g> .\n<urn:a> <urn:q> \"2\" <urn:g> .\n",
    )
    .unwrap();
    expect(dir, &["load", "--create", "--store", "db", "data.nq"], 0);
    let at = ["--store", "db"];
    expect(
        dir,
        &["graph", "analysis", "run", "facts", "--store", "db"],
        1,
    );
    expect(
        dir,
        &["graph", "analysis", "define", "facts", "--store", "db"],
        2,
    );

    let defined = analysis(dir, &at, &["define", "facts", "--graph", "urn:g"]);
    assert_eq!(defined["changed"], true);
    let status = analysis(dir, &at, &["status", "facts"]);
    assert!(status["run"].is_null(), "{status}");
    expect(
        dir,
        &["graph", "analysis", "results", "facts", "--store", "db"],
        1,
    );

    std::fs::write(
        dir.join("plan.json"),
        r#"{"executor":{"kind":"count","predicate":"urn:p"}}"#,
    )
    .unwrap();
    let run = analysis(dir, &at, &["run", "facts", "--plan", "plan.json"]);
    assert_eq!(run["run"]["state"], "succeeded", "{run}");
    assert_eq!(
        run["run"]["analysis"]["assessment"]["conclusion"]["value"],
        1
    );
    let update = "INSERT DATA { GRAPH <urn:g> { <urn:b> <urn:p> 1 } }";
    expect(dir, &["update", "--store", "db", update], 0);
    assert_eq!(
        analysis(dir, &at, &["results", "facts"])["freshness"],
        "stale"
    );
    let again = analysis(dir, &at, &["reconcile", "facts"]);
    assert_eq!(again["action"], "recompute");
    let results = analysis(dir, &at, &["results", "facts"]);
    assert_eq!(results["freshness"], "current");
    assert_eq!(results["assessment"]["conclusion"]["value"], 2);
    assert_eq!(results["job"]["run"], again["run"]["id"]);
    let text = common::stdout(&expect(
        dir,
        &["graph", "analysis", "results", "facts", "--store", "db"],
        0,
    ));
    assert!(
        text.starts_with("facts: count 2, current at commit"),
        "{text}"
    );

    // a plan file already says what the plan's flags say
    let both = [
        "graph",
        "analysis",
        "run",
        "facts",
        "--store",
        "db",
        "--plan",
        "plan.json",
        "--automatic",
    ];
    expect(dir, &both, 2);
    let targets = [
        "graph",
        "analysis",
        "status",
        "facts",
        "--store",
        "db",
        "--server",
        "http://127.0.0.1:1",
    ];
    expect(dir, &targets, 2);
    assert!(!dir.join("nowhere").exists());
    expect(
        dir,
        &["graph", "analysis", "status", "facts", "--store", "nowhere"],
        1,
    );
    assert!(!dir.join("nowhere").exists());
}

#[cfg(feature = "auth")]
#[test]
fn a_server_evaluates_analyses_and_links_their_jobs() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let (_server, port) = common::ServerProcess::start(
        common::serve()
            .current_dir(dir)
            .args(["--data-dir", "data"])
            .env_remove("SPARKLES_AUTH_CONFIG")
            .env_remove("SPARKLES_BACKUP_CONFIG"),
        &dir.join("server.log"),
    );
    common::wait_ready(port);
    let url = format!("http://127.0.0.1:{port}");
    expect(dir, &["dataset", "create", "wiki", "--server", &url], 0);
    let at = ["--server", url.as_str(), "--dataset", "wiki"];
    let insert = |subject: &str| {
        let update = format!("INSERT DATA {{ GRAPH <urn:g> {{ <{subject}> <urn:p> 1 }} }}");
        expect(dir, &[&["update"][..], &at, &[update.as_str()]].concat(), 0);
    };
    insert("urn:a");

    let defined = analysis(dir, &at, &["define", "facts", "--graph", "urn:g"]);
    // an invalid wait is refused before anything is submitted
    let bad = [
        &["graph", "analysis", "run", "facts", "--wait", "NaN"][..],
        &at,
    ]
    .concat();
    expect(dir, &bad, 2);
    assert!(analysis(dir, &at, &["status", "facts"])["run"].is_null());
    assert_eq!(
        defined["definition"]["submitters"][0],
        "urn:x-sparkles:principal:local"
    );
    let run = analysis(dir, &at, &["run", "facts", "--wait", "60"]);
    assert_eq!(run["run"]["state"], "succeeded", "{run}");
    let id = run["run"]["id"].as_str().unwrap();
    assert_eq!(
        run["job"]["href"],
        format!("/api/v1/datasets/wiki/jobs/{id}")
    );
    assert_eq!(
        analysis(dir, &at, &["reconcile", "facts"])["action"],
        "current"
    );

    insert("urn:b");
    assert_eq!(
        analysis(dir, &at, &["results", "facts"])["freshness"],
        "stale"
    );
    let again = analysis(dir, &at, &["reconcile", "facts", "--wait", "60"]);
    assert_eq!(again["action"], "recompute");
    let results = analysis(dir, &at, &["results", "facts"]);
    assert_eq!(results["freshness"], "current");
    assert_eq!(results["assessment"]["conclusion"]["value"], 2);
    let first = analysis(dir, &at, &["status", "facts", "--run", id]);
    assert_eq!(first["run"]["analysis"]["freshness"], "superseded");
}

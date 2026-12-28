//! The branch operations of F09's Phase 2 as the real binary: `sparkles merge
//! --squash`, `sparkles revert`, `sparkles cherry-pick`, renames, deletions that
//! re-parent, and exempt predicates.

use crate::common::{self, run_local as run, stderr as err, stdout as out};

use std::path::Path;
use std::process::Output;

#[track_caller]
fn ok(dir: &Path, args: &[&str]) -> Output {
    let o = run(dir, args);
    common::assert_success(&o, args);
    o
}

fn seed(dir: &Path) {
    ok(
        dir,
        &[
            "update",
            "--create",
            "--store",
            "db",
            "INSERT DATA { <urn:a> <urn:age> 30 }",
        ],
    );
}

fn update(dir: &Path, branch: &str, text: &str) {
    ok(dir, &["update", "--store", "db", "--branch", branch, text]);
}

fn subjects(dir: &Path, branch: &str) -> String {
    out(&ok(
        dir,
        &[
            "query",
            "--store",
            "db",
            "--branch",
            branch,
            "--format",
            "csv",
            "SELECT ?s { ?s ?p ?o } ORDER BY ?s",
        ],
    ))
}

#[test]
fn a24_a25_squash_and_revert() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    seed(dir);
    ok(dir, &["branch", "create", "--store", "db", "dev"]);
    update(dir, "dev", "INSERT DATA { <urn:c> <urn:p> 1 }");
    let o = ok(
        dir,
        &["branch", "merge", "--store", "db", "dev", "--squash"],
    );
    assert!(out(&o).contains("merged (squash)"), "{}", out(&o));
    assert!(subjects(dir, "main").contains("urn:c"));
    // commit 2 of main is the squash; revert it
    let o = ok(dir, &["branch", "revert", "--store", "db", "2"]);
    assert!(out(&o).contains("revert commit 2 on main"), "{}", out(&o));
    assert!(
        out(&o).contains("changed: +0 -1 as commit 3"),
        "{}",
        out(&o)
    );
    assert!(!subjects(dir, "main").contains("urn:c"));
    let o = ok(
        dir,
        &["branch", "revert", "--store", "db", "2", "--format", "json"],
    );
    let j: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(j["upToDate"], true, "{j}");
    // a conflicting revert exits 2
    update(
        dir,
        "main",
        "DELETE DATA { <urn:a> <urn:age> 30 } ; INSERT DATA { <urn:a> <urn:age> 31 }",
    );
    let o = run(dir, &["branch", "revert", "--store", "db", "1"]);
    assert_eq!(o.status.code(), Some(2), "{}{}", out(&o), err(&o));
    assert!(
        out(&o).contains("CONFLICT  <urn:a> <urn:age>"),
        "{}",
        out(&o)
    );
    ok(
        dir,
        &[
            "branch",
            "revert",
            "--store",
            "db",
            "1",
            "--on-conflict",
            "theirs",
        ],
    );
    assert!(!subjects(dir, "main").contains("urn:a"));
    // on a branch, with the global --branch
    ok(
        dir,
        &["branch", "revert", "--store", "db", "--branch", "dev", "2"],
    );
    assert!(!subjects(dir, "dev").contains("urn:c"));
}

#[test]
fn a26_cherry_pick() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    seed(dir);
    ok(dir, &["branch", "create", "--store", "db", "dev"]);
    update(dir, "dev", "INSERT DATA { <urn:c> <urn:p> 1 }");
    update(dir, "dev", "INSERT DATA { <urn:d> <urn:p> 1 }");
    let o = ok(dir, &["branch", "cherry-pick", "--store", "db", "dev", "3"]);
    assert!(
        out(&o).contains("cherry-pick commit 3 of dev into main"),
        "{}",
        out(&o)
    );
    assert!(
        out(&o).contains("changed: +1 -0 as commit 2"),
        "{}",
        out(&o)
    );
    let main = subjects(dir, "main");
    assert!(main.contains("urn:d") && !main.contains("urn:c"), "{main}");
    let o = ok(dir, &["branch", "cherry-pick", "--store", "db", "dev", "3"]);
    assert!(out(&o).contains("nothing to change"), "{}", out(&o));
    // into another branch, with the global --branch
    ok(dir, &["branch", "create", "--store", "db", "qa"]);
    ok(
        dir,
        &[
            "branch",
            "cherry-pick",
            "--store",
            "db",
            "--branch",
            "qa",
            "dev",
            "2",
        ],
    );
    assert!(subjects(dir, "qa").contains("urn:c"));
}

#[test]
fn a27_replay() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    seed(dir);
    ok(dir, &["branch", "create", "--store", "db", "dev"]);
    update(dir, "dev", "INSERT DATA { <urn:c> <urn:p> 1 }");
    update(dir, "dev", "INSERT DATA { <urn:d> <urn:p> 1 }");
    let o = ok(
        dir,
        &["branch", "merge", "--store", "db", "dev", "--replay"],
    );
    assert!(
        out(&o).contains("merged (replay): +2 -0 as commit 3"),
        "{}",
        out(&o)
    );
    assert_eq!(subjects(dir, "main"), subjects(dir, "dev"));
    let o = ok(dir, &["log", "--store", "db", "--format", "json"]);
    let text = out(&o);
    assert!(
        text.contains("\"seq\": 3") || text.contains("\"seq\":3"),
        "{text}"
    );
}

/// The log marks the commits a point-in-time read can still see, so it fails when it
/// cannot tell rather than marking none of them.
#[test]
fn the_log_reports_an_unreadable_current() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    seed(dir);
    let current = dir.join("db/CURRENT");
    std::fs::remove_file(&current).unwrap();
    std::fs::create_dir(&current).unwrap();
    let args = ["log", "--store", "db", "--format", "json"];
    let o = run(dir, &args);
    assert!(!o.status.success(), "{}", out(&o));
    assert!(err(&o).contains("readable commits"), "{}", err(&o));
}

#[test]
fn a28_a29_rename_and_delete_with_reparent() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    seed(dir);
    ok(dir, &["branch", "create", "--store", "db", "dev"]);
    update(dir, "dev", "INSERT DATA { <urn:c> <urn:p> 1 }");
    let o = ok(dir, &["branch", "rename", "--store", "db", "dev", "work"]);
    assert!(
        err(&o).contains("renamed branch dev to work"),
        "{}",
        err(&o)
    );
    assert!(subjects(dir, "work").contains("urn:c"));
    let o = run(
        dir,
        &["query", "--store", "db", "--branch", "dev", "ASK {}"],
    );
    assert!(!o.status.success());
    ok(
        dir,
        &[
            "branch", "create", "--store", "db", "feat", "--from", "work",
        ],
    );
    let o = run(dir, &["branch", "delete", "--yes", "--store", "db", "work"]);
    assert!(!o.status.success());
    assert!(err(&o).contains("re-parent"), "{}", err(&o));
    ok(
        dir,
        &[
            "branch",
            "delete",
            "--yes",
            "--store",
            "db",
            "work",
            "--reparent",
        ],
    );
    let o = ok(dir, &["branch", "list", "--store", "db"]);
    let text = out(&o);
    assert!(
        text.contains("(deleted)@2") && !text.contains("work"),
        "{text}"
    );
    assert!(subjects(dir, "feat").contains("urn:c"));
}

#[test]
fn a30_exempt_predicates() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    let label = "http://www.w3.org/2000/01/rdf-schema#label";
    seed(dir);
    ok(dir, &["branch", "create", "--store", "db", "dev"]);
    update(
        dir,
        "main",
        &format!("INSERT DATA {{ <urn:a> <{label}> \"ours\" }}"),
    );
    update(
        dir,
        "dev",
        &format!("INSERT DATA {{ <urn:a> <{label}> \"theirs\" }}"),
    );
    let o = run(
        dir,
        &["branch", "merge", "--store", "db", "dev", "--dry-run"],
    );
    assert_eq!(o.status.code(), Some(2), "{}{}", out(&o), err(&o));
    let o = ok(
        dir,
        &[
            "branch",
            "merge",
            "--store",
            "db",
            "dev",
            "--dry-run",
            "--exempt",
            label,
        ],
    );
    assert!(out(&o).contains("would merge"), "{}", out(&o));
    let o = ok(dir, &["branch", "exempt", "--store", "db", label]);
    assert_eq!(out(&o).trim(), format!("<{label}>"));
    ok(dir, &["branch", "merge", "--store", "db", "dev"]);
    let o = ok(dir, &["branch", "exempt", "--store", "db", "--clear"]);
    assert!(out(&o).contains("no predicates"), "{}", out(&o));
}

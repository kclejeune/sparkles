//! `sparkles branch`, `sparkles merge` and the global `--branch` as the real binary
//! (spec F09, A22): branches of a local database, merges with and without conflicts,
//! and the branch listing of a database a server holds.

use crate::common::{self, BIN, run_local as run, stderr as err, stdout as out};

use std::path::Path;
use std::process::{Command, Output};

#[track_caller]
fn ok(dir: &Path, args: &[&str]) -> Output {
    let o = run(dir, args);
    common::assert_success(&o, args);
    o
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
fn a22_branches_and_merges_on_a_local_database() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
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
    let o = ok(dir, &["branch", "create", "--store", "db", "dev"]);
    assert!(
        err(&o).contains("created branch dev from main@1"),
        "{}",
        err(&o)
    );
    let o = ok(
        dir,
        &[
            "update",
            "--store",
            "db",
            "--branch",
            "dev",
            "INSERT DATA { <urn:c> <urn:p> 1 }",
        ],
    );
    assert!(err(&o).contains("commit 2"), "{}", err(&o));
    assert!(subjects(dir, "dev").contains("urn:c"));
    assert!(!subjects(dir, "main").contains("urn:c"));
    // the listing
    let o = ok(dir, &["branch", "list", "--store", "db"]);
    let text = out(&o);
    assert!(text.starts_with("branch"), "{text}");
    assert!(text.contains("dev") && text.contains("main@1"), "{text}");
    // a fast-forward merge exits 0
    let o = run(dir, &["branch", "merge", "--store", "db", "dev"]);
    assert_eq!(o.status.code(), Some(0), "{}{}", out(&o), err(&o));
    assert!(out(&o).contains("merged (fast-forward)"), "{}", out(&o));
    assert!(subjects(dir, "main").contains("urn:c"));
    let o = run(dir, &["branch", "merge", "--store", "db", "dev"]);
    assert!(out(&o).contains("up to date"), "{}", out(&o));

    // a conflict exits 2 and prints the cell
    ok(
        dir,
        &[
            "update",
            "--store",
            "db",
            "DELETE DATA { <urn:a> <urn:age> 30 } ; INSERT DATA { <urn:a> <urn:age> 31 }",
        ],
    );
    ok(
        dir,
        &[
            "update",
            "--store",
            "db",
            "--branch",
            "dev",
            "DELETE DATA { <urn:a> <urn:age> 30 } ; INSERT DATA { <urn:a> <urn:age> 32 }",
        ],
    );
    let o = run(dir, &["branch", "merge", "--store", "db", "dev"]);
    assert_eq!(o.status.code(), Some(2), "{}{}", out(&o), err(&o));
    let text = out(&o);
    assert!(text.contains("CONFLICT  <urn:a> <urn:age>"), "{text}");
    assert!(text.contains("base    30"), "{text}");
    assert!(text.contains("ours    31   (main)"), "{text}");
    assert!(text.contains("theirs  32   (dev)"), "{text}");
    assert!(text.contains("1 conflict, nothing merged"), "{text}");
    // resolved by a file
    std::fs::write(
        dir.join("r.json"),
        r#"[{"graph": null, "subject": "<urn:a>", "predicate": "<urn:age>", "take": "theirs"}]"#,
    )
    .unwrap();
    let o = run(
        dir,
        &[
            "branch",
            "merge",
            "--store",
            "db",
            "dev",
            "--resolve",
            "r.json",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}{}", out(&o), err(&o));
    let o = ok(
        dir,
        &[
            "query",
            "--store",
            "db",
            "--format",
            "csv",
            "SELECT ?o { <urn:a> <urn:age> ?o }",
        ],
    );
    assert!(
        out(&o).contains("32") && !out(&o).contains("31"),
        "{}",
        out(&o)
    );
    // the branch's own log, and a dump of the branch
    let o = ok(
        dir,
        &[
            "log", "--store", "db", "--branch", "dev", "--format", "json",
        ],
    );
    assert!(out(&o).contains("\"seq\""), "{}", out(&o));
    let o = ok(dir, &["dump", "--store", "db", "--branch", "dev"]);
    assert!(out(&o).contains("<urn:c>"), "{}", out(&o));
    // protection and deletion
    ok(dir, &["branch", "protect", "--store", "db", "dev"]);
    let o = run(
        dir,
        &[
            "update",
            "--store",
            "db",
            "--branch",
            "dev",
            "INSERT DATA { <urn:x> <urn:p> 1 }",
        ],
    );
    assert!(!o.status.success());
    assert!(err(&o).contains("protected"), "{}", err(&o));
    ok(dir, &["branch", "protect", "--store", "db", "dev", "--off"]);
    ok(dir, &["branch", "delete", "--yes", "--store", "db", "dev"]);
    let o = run(dir, &["branch", "show", "--store", "db", "dev"]);
    assert!(!o.status.success());
    // a command that takes no branch refuses one
    let o = run(
        dir,
        &["dataset", "verify", "--store", "db", "--branch", "x"],
    );
    assert!(!o.status.success());
}

#[test]
fn item62_audit_local_branch_create_delete_records_actual_branch_identity() {
    let dir = tempfile::tempdir().unwrap();
    ok(
        dir.path(),
        &[
            "update",
            "--create",
            "--store",
            "db",
            "INSERT DATA { <urn:local> <urn:p> 1 }",
        ],
    );
    let audited = |args: &[&str]| {
        let output = Command::new(BIN)
            .current_dir(dir.path())
            .args(["--log-format", "json"])
            .args(args)
            .env_remove("SPARKLES_SERVER")
            .env("RUST_LOG", "sparkles::audit=info")
            .env("USER", "audit-local")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stderr)
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .filter(|record| record["target"] == "sparkles::audit")
            .collect::<Vec<_>>()
    };
    let created = audited(&["branch", "create", "--store", "db", "audit-review"]);
    let info = ok(
        dir.path(),
        &[
            "branch",
            "show",
            "--store",
            "db",
            "audit-review",
            "--format",
            "json",
        ],
    );
    let info: serde_json::Value = serde_json::from_slice(&info.stdout).unwrap();
    let deleted = audited(&["branch", "delete", "--yes", "--store", "db", "audit-review"]);
    for (name, events) in [("branch_created", created), ("branch_deleted", deleted)] {
        assert_eq!(
            events.len(),
            1,
            "missing or duplicate local {name} audit event: {events:?}"
        );
        assert_eq!(events[0]["fields"]["event"], name);
        assert_eq!(events[0]["fields"]["principal"], "local:audit-local");
        assert_eq!(events[0]["fields"]["branch"], "audit-review");
        if name == "branch_created" {
            assert_eq!(events[0]["fields"]["branch_id"], info["id"]);
        } else {
            assert!(events[0]["fields"].get("branch_id").is_none());
        }
    }
}

#[test]
fn a22_the_listing_reads_the_files_while_a_server_holds_the_database() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    ok(
        dir,
        &[
            "update",
            "--create",
            "--store",
            "db",
            "INSERT DATA { <urn:a> <urn:p> 1 }",
        ],
    );
    ok(
        dir,
        &[
            "branch", "create", "--store", "db", "dev", "--note", "a test",
        ],
    );
    let (mut child, port) = common::ServerProcess::start(
        common::serve()
            .arg("--mount")
            .arg(format!("ds={}", dir.join("db").display()))
            .arg("--data-dir")
            .arg(dir.join("data")),
        &dir.join("server.log"),
    );
    common::wait_ready(port);
    let o = run(
        dir,
        &["branch", "list", "--store", "db", "--format", "json"],
    );
    #[cfg(feature = "auth")]
    let remote = {
        let base = format!("http://127.0.0.1:{port}");
        run(
            dir,
            &[
                "branch",
                "merge",
                "--server",
                &base,
                "--dataset",
                "ds",
                "dev",
                "--dry-run",
            ],
        )
    };
    let _ = child.kill();
    let _ = child.wait();
    assert!(o.status.success(), "{}", err(&o));
    let list: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(list[0]["name"], "main");
    assert_eq!(list[1]["name"], "dev");
    assert_eq!(list[1]["note"], "a test");
    assert_eq!(list[1]["from"]["branch"], "main");
    #[cfg(feature = "auth")]
    {
        assert_eq!(
            remote.status.code(),
            Some(0),
            "{}{}",
            out(&remote),
            err(&remote)
        );
        assert!(out(&remote).contains("up to date"), "{}", out(&remote));
    }
}

/// A local merge into a named branch judges its gate suites with the dataset's stored
/// queries, which live at the owner's root, as a server merge does, not with the
/// branch directory's (C31).
#[test]
fn a_local_merge_into_a_named_branch_reads_the_owner_stored_queries() {
    const SUITE: &str = "urn:example:release";
    const CHECK: &str = "urn:example:release#no-bad";
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    {
        let ds = sparkles::Dataset::open(dir.join("db")).unwrap();
        let text = "SELECT ?s WHERE { ?s a <urn:Bad> }";
        let def: sparkles::stored::Definition =
            serde_json::from_value(serde_json::json!({ "query": text })).unwrap();
        ds.queries().put("bad", def, Default::default()).unwrap();
        let digest = sparkles::managed::settings_digest(text.as_bytes());
        ds.update(&format!(
            "PREFIX chk: <urn:x-sparkles:checks#>
             INSERT DATA {{ GRAPH <{SUITE}> {{
               <{SUITE}> a chk:Suite ; chk:check <{CHECK}> .
               <{CHECK}> a chk:QueryCheck ; chk:storedQuery \"bad\" ;
                 chk:storedQueryVersion 1 ; chk:storedQueryDigest \"{digest}\" .
             }} }}"
        ))
        .unwrap();
        ds.create_branch("rel", &Default::default()).unwrap();
        ds.create_branch("dev", &Default::default()).unwrap();
        ds.set_branch_protected("rel", true).unwrap();
        sparkles::gate::merge::require(ds.store(), "rel", &[SUITE.to_string()]).unwrap();
        ds.branch("dev")
            .unwrap()
            .update("INSERT DATA { <urn:x> a <urn:Good> }")
            .unwrap();
    }
    let o = run(
        dir,
        &["branch", "merge", "--store", "db", "dev", "--into", "rel"],
    );
    assert_eq!(o.status.code(), Some(0), "{}{}", out(&o), err(&o));
}

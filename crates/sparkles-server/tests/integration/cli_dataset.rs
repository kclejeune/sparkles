//! The actual dataset CLI against a stopped catalog and a running server.
#[cfg(feature = "auth")]
use crate::common;

use serde_json::Value as J;
use std::path::Path;
use std::process::{Command, Output};
const BIN: &str = env!("CARGO_BIN_EXE_sparkles");
fn run(dir: &Path, args: &[&str]) -> Output {
    Command::new(BIN)
        .current_dir(dir)
        .args(args)
        .env_remove("SPARKLES_SERVER")
        .env_remove("SPARKLES_TOKEN")
        .env("XDG_CONFIG_HOME", dir.join("config"))
        .output()
        .unwrap()
}
fn ok(dir: &Path, args: &[&str]) -> J {
    let out = run(dir, args);
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}
#[test]
fn catalog_dataset_cli_crud_clone_and_lock() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let create = ok(
        dir,
        &[
            "dataset",
            "create",
            "wiki",
            "--data-dir",
            "data",
            "--format",
            "json",
        ],
    );
    let id = create["id"].clone();
    assert_eq!(create["name"], "wiki");
    let updated = run(
        dir,
        &[
            "update",
            "--store",
            "data/databases/wiki",
            "INSERT DATA {<urn:s> <urn:p> 1}",
        ],
    );
    assert!(
        updated.status.success(),
        "{}",
        String::from_utf8_lossy(&updated.stderr)
    );
    let cloned = ok(
        dir,
        &[
            "dataset",
            "clone",
            "--dataset",
            "wiki",
            "--to",
            "copy",
            "--data-dir",
            "data",
            "--at",
            "1",
            "--format",
            "json",
        ],
    );
    assert_ne!(cloned["id"], id);
    let renamed = ok(
        dir,
        &[
            "dataset",
            "rename",
            "wiki",
            "renamed",
            "--data-dir",
            "data",
            "--format",
            "json",
        ],
    );
    assert_eq!(renamed["id"], id);
    assert_eq!(
        ok(
            dir,
            &["dataset", "list", "--data-dir", "data", "--format", "json"]
        )["datasets"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    ok(
        dir,
        &[
            "dataset",
            "delete",
            "--yes",
            "copy",
            "--data-dir",
            "data",
            "--format",
            "json",
        ],
    );
    assert!(
        !run(dir, &["dataset", "create", "../bad", "--data-dir", "data"])
            .status
            .success()
    );
    assert!(
        !run(
            dir,
            &[
                "dataset",
                "delete",
                "--yes",
                "missing",
                "--data-dir",
                "data"
            ]
        )
        .status
        .success()
    );
    let _lock = sparkles::Catalog::open(dir.join("data"), Default::default()).unwrap();
    let locked = run(dir, &["dataset", "list", "--data-dir", "data"]);
    assert!(!locked.status.success());
    assert!(String::from_utf8_lossy(&locked.stderr).contains("in use by another process"));
}

#[test]
fn item62_audit_dataset_commands_log_local_identity_and_actual_clone_commit() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let audited = |args: &[&str]| {
        let output = Command::new(BIN)
            .current_dir(dir)
            .args(["--log-format", "json"])
            .args(args)
            .env_remove("SPARKLES_SERVER")
            .env_remove("SPARKLES_TOKEN")
            .env("XDG_CONFIG_HOME", dir.join("config"))
            .env("RUST_LOG", "sparkles::audit=info")
            .env("USER", "audit-local")
            .output()
            .unwrap();
        let events: Vec<J> = String::from_utf8_lossy(&output.stderr)
            .lines()
            .filter_map(|line| serde_json::from_str::<J>(line).ok())
            .filter(|record| record["target"] == "sparkles::audit")
            .collect();
        (output, events)
    };
    let (created, create_events) = audited(&[
        "dataset",
        "create",
        "audit-source",
        "--data-dir",
        "data",
        "--format",
        "json",
    ]);
    assert!(
        created.status.success(),
        "{}",
        String::from_utf8_lossy(&created.stderr)
    );
    let source: J = serde_json::from_slice(&created.stdout).unwrap();
    for number in [1, 2] {
        let updated = run(
            dir,
            &[
                "update",
                "--store",
                "data/databases/audit-source",
                &format!("INSERT DATA {{ <urn:local:{number}> <urn:p> {number} }}"),
            ],
        );
        assert!(
            updated.status.success(),
            "{}",
            String::from_utf8_lossy(&updated.stderr)
        );
    }
    let (cloned, clone_events) = audited(&[
        "dataset",
        "clone",
        "--dataset",
        "audit-source",
        "--to",
        "audit-copy",
        "--at",
        "1",
        "--data-dir",
        "data",
        "--format",
        "json",
    ]);
    assert!(
        cloned.status.success(),
        "{}",
        String::from_utf8_lossy(&cloned.stderr)
    );
    let target: J = serde_json::from_slice(&cloned.stdout).unwrap();
    let (deleted, delete_events) = audited(&[
        "dataset",
        "delete",
        "--yes",
        "audit-source",
        "--data-dir",
        "data",
        "--format",
        "json",
    ]);
    assert!(
        deleted.status.success(),
        "{}",
        String::from_utf8_lossy(&deleted.stderr)
    );
    let value: J = serde_json::from_slice(&deleted.stdout).unwrap();
    assert_eq!(value["deleted"], "audit-source");
    for (name, events) in [
        ("dataset_created", &create_events),
        ("dataset_cloned", &clone_events),
        ("dataset_deleted", &delete_events),
    ] {
        assert_eq!(
            events.len(),
            1,
            "missing or duplicate local {name} audit event: {events:?}"
        );
        assert_eq!(events[0]["fields"]["event"], name);
        assert_eq!(events[0]["fields"]["principal"], "local:audit-local");
    }
    assert_eq!(create_events[0]["fields"]["id"], source["id"]);
    assert_eq!(clone_events[0]["fields"]["id"], target["id"]);
    assert_eq!(clone_events[0]["fields"]["source_commit"], 1);
    assert_eq!(delete_events[0]["fields"]["id"], source["id"]);
    assert!(delete_events[0]["fields"].get("quads").is_none());
    let (failed, events) = audited(&[
        "dataset",
        "delete",
        "--yes",
        "missing",
        "--data-dir",
        "data",
        "--format",
        "json",
    ]);
    assert!(!failed.status.success());
    assert_eq!(
        events.len(),
        1,
        "missing local failure audit event: {events:?}"
    );
    assert_eq!(events[0]["fields"]["event"], "dataset_admin_failed");
    assert!(events[0]["fields"]["code"].is_string());
}

#[cfg(feature = "auth")]
#[test]
fn online_dataset_cli_crud_clone() {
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
    let created = ok(
        dir,
        &[
            "dataset", "create", "wiki", "--server", &url, "--format", "json",
        ],
    );
    let id = created["id"].clone();
    assert!(id.is_string());
    let copied = ok(
        dir,
        &[
            "dataset",
            "clone",
            "--dataset",
            "wiki",
            "--to",
            "copy",
            "--server",
            &url,
            "--format",
            "json",
        ],
    );
    assert_ne!(copied["id"], id);
    let renamed = ok(
        dir,
        &[
            "dataset", "rename", "wiki", "renamed", "--server", &url, "--format", "json",
        ],
    );
    assert_eq!(renamed["id"], id);
    assert_eq!(
        ok(
            dir,
            &["dataset", "list", "--server", &url, "--format", "json"]
        )["datasets"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    ok(
        dir,
        &[
            "dataset", "delete", "--yes", "copy", "--server", &url, "--format", "json",
        ],
    );
}

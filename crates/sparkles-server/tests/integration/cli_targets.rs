//! Target precedence for mixed local and remote CLI routes.

use std::path::Path;
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_sparkles");
const LOCAL_WRITE: &str = "INSERT DATA { <urn:ambient-local> <urn:p> 1 }";
const AMBIGUOUS_WRITE: &str = "INSERT DATA { <urn:ambiguous> <urn:p> 1 }";
// An invalid URL makes a mistaken remote selection fail before network I/O.
const SERVER: &str = "invalid://remote";

fn run(dir: &Path, ambient: Option<&str>, args: &[&str]) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.current_dir(dir)
        .env("XDG_CONFIG_HOME", dir.join("config"))
        .env("RUST_LOG", "off")
        .env_remove("SPARKLES_SERVER")
        .env_remove("SPARKLES_TOKEN")
        .env_remove("RUST_BACKTRACE")
        .env_remove("RUST_LIB_BACKTRACE")
        .args(args);
    if let Some(server) = ambient {
        cmd.env("SPARKLES_SERVER", server);
    }
    cmd.output().unwrap()
}

fn ask(dir: &Path, ambient: Option<&str>, query: &str) -> bool {
    let result = run(
        dir,
        ambient,
        &["query", "--store", "db", "--format", "json", query],
    );
    assert_eq!(
        result.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let answer: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    answer["boolean"].as_bool().unwrap()
}

#[test]
fn an_ambient_server_does_not_override_explicit_local_targets() {
    let dir = tempfile::tempdir().unwrap();
    let result = run(
        dir.path(),
        Some(SERVER),
        &["update", "--create", "--store", "db", LOCAL_WRITE],
    );
    assert_eq!(
        result.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(result.stdout.is_empty());
    assert!(ask(
        dir.path(),
        Some(SERVER),
        "ASK { <urn:ambient-local> <urn:p> 1 }"
    ));
}

#[test]
fn explicit_local_and_remote_targets_refuse_before_writing() {
    let dir = tempfile::tempdir().unwrap();
    let initial = run(
        dir.path(),
        None,
        &["update", "--create", "--store", "db", LOCAL_WRITE],
    );
    assert_eq!(
        initial.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&initial.stderr)
    );

    let result = run(
        dir.path(),
        None,
        &[
            "update",
            "--store",
            "db",
            "--server",
            SERVER,
            "--dataset",
            "ds",
            AMBIGUOUS_WRITE,
        ],
    );
    let wrote = ask(dir.path(), None, "ASK { <urn:ambiguous> <urn:p> 1 }");
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert_eq!((result.status.code(), wrote), (Some(2), false), "{stderr}");
    assert!(result.stdout.is_empty());
    assert!(
        stderr.contains("--store") && stderr.contains("--server"),
        "{stderr}"
    );
}

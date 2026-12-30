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

#[test]
#[cfg(target_os = "linux")]
fn implicit_discovery_is_read_only_and_layout_is_per_instance() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    let invoke = |args: &[&str]| {
        Command::new(BIN)
            .current_dir(p)
            .env_remove("SPARKLES_CONFIG")
            .env("XDG_CONFIG_HOME", p.join("cfg"))
            .env("XDG_DATA_HOME", p.join("data"))
            .args(args)
            .output()
            .unwrap()
    };
    let list = ["instance", "list", "--format", "json"];
    assert!(invoke(&list).status.success());
    assert!(!p.join("cfg").exists());
    let add = invoke(&[
        "instance",
        "add",
        "desk",
        "--embedded",
        "--environment",
        "local",
        "--layout",
        "xdg",
    ]);
    assert!(
        add.status.success(),
        "{}",
        String::from_utf8_lossy(&add.stderr)
    );
    assert!(!p.join("data").exists());
    let root = p.join("cfg/io.github.kclejeune.sparkles/sparkles.jsonc");
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(root.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        let xdg = p.join("cfg/sparkles");
        std::fs::create_dir_all(&xdg).unwrap();
        std::fs::hard_link(&root, xdg.join("sparkles.yaml")).unwrap();
        assert!(invoke(&list).status.success());
        std::fs::write(xdg.join("sparkles.json"), r#"{"version":1}"#).unwrap();
        let ambiguous = invoke(&list);
        assert!(!ambiguous.status.success());
        let error = String::from_utf8_lossy(&ambiguous.stderr);
        assert!(
            error.contains("sparkles.jsonc") && error.contains("--config"),
            "{error}"
        );
    }
    let selected = invoke(&[&list[..], &["--config", root.to_str().unwrap()]].concat());
    let v: serde_json::Value = serde_json::from_slice(&selected.stdout).unwrap();
    assert_eq!(
        v["instances"]["desk"]["target"],
        p.join("data/sparkles/workspaces/desk").to_str().unwrap()
    );
}

#[test]
fn explicit_local_targets_and_bare_queries_ignore_broken_discovery() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    std::fs::create_dir_all(p.join("config/sparkles")).unwrap();
    std::fs::write(
        p.join("config/sparkles/sparkles.yaml"),
        "version: 1\ndefaultInstance: unknown",
    )
    .unwrap();
    std::fs::write(p.join("in.ttl"), "<urn:a> <urn:b> <urn:c> .").unwrap();
    for args in [
        &["query", "ASK {}"][..],
        &["query", "--input", "in.ttl", "ASK {}"],
        &["update", "--create", "--store", "db", LOCAL_WRITE],
    ] {
        let o = run(p, None, args);
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    }
    assert!(
        !run(p, None, &["query", "--dataset", "ds", "ASK {}"])
            .status
            .success()
    );
}

#[cfg(feature = "auth")]
#[test]
fn probe_accepts_old_host_port_and_explicit_named_server() {
    use super::cli_update_support::HttpProbe;
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    let probe = HttpProbe::new(Some(("200 OK", "{}")));
    let host = probe.url.strip_prefix("http://").unwrap();
    std::fs::write(p.join("root.yml"),format!("version: 1\ninstances:\n  local: {{kind: remote, environment: local, dataset: books, url: '{}/graphs/'}}\n",probe.url)).unwrap();
    for args in [
        &["server", "ready", "--server", host][..],
        &["server", "live", "--server=@local", "--config=root.yml"],
        &[
            "--config",
            "root.yml",
            "server",
            "ready",
            "--profile",
            "local",
        ],
    ] {
        let o = run(p, None, args);
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    }
    let requests = probe.finish();
    assert_eq!(requests.len(), 3);
    for (r, path) in requests.iter().zip([
        "/api/v1/server/ready",
        "/graphs/api/v1/server/live",
        "/graphs/api/v1/datasets/books/ready",
    ]) {
        assert_eq!(r.line, format!("GET {path} HTTP/1.1\r\n"));
    }
}

#[test]
fn discovery_distinguishes_reasoning_and_instance_profiles() {
    let d = tempfile::tempdir().unwrap();
    let o = run(d.path(), None, &["help", "--all", "--format", "json"]);
    let value: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let lookup = |path: &[&str]| {
        value["commands"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["path"] == serde_json::json!(path))
            .unwrap()
    };
    for action in ["add", "remove", "set-default", "set-startup", "list"] {
        assert!(
            lookup(&["instance", action])["flags"]
                .as_array()
                .unwrap()
                .contains(&serde_json::json!("config"))
        );
    }
    assert_eq!(
        lookup(&["query"])["instanceSelectors"]["beforeCommand"],
        "--profile NAME"
    );
    assert!(lookup(&["query"])["instanceSelectors"]["afterCommand"].is_null());
    assert_eq!(
        lookup(&["update"])["instanceSelectors"]["afterCommand"],
        "--profile NAME"
    );
}

#[test]
fn invalid_documents_cannot_turn_offline_mapping_into_remote_access() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    std::fs::write(p.join("root.yml"), "version: 1\ndefaultInstance: missing").unwrap();
    let o = run(
        p,
        Some("@unknown"),
        &[
            "graph", "mapping", "apply", "example", "--config", "root.yml",
        ],
    );
    assert!(!o.status.success());
    let error = String::from_utf8_lossy(&o.stderr);
    assert!(
        (error.contains("--store") || error.contains("--loc"))
            && !error.contains("defaultInstance"),
        "{error}"
    );
}

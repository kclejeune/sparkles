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
#[cfg(unix)]
fn xdg_bootstrap_and_layout_changes_preserve_existing_catalogs() {
    let home = tempfile::tempdir().unwrap();
    let p = home.path();
    let mut command = Command::new(BIN);
    command
        .current_dir(p)
        .env_remove("SPARKLES_CONFIG")
        .env_remove("SPARKLES_SERVER")
        .env("HOME", p)
        .env("XDG_CONFIG_HOME", "")
        .env("XDG_DATA_HOME", "")
        .args(["instance", "list", "--format", "json"]);
    let xdg = p.join(".config/sparkles");
    std::fs::create_dir_all(&xdg).unwrap();
    let root = xdg.join("sparkles.yaml");
    std::fs::write(
        &root,
        "version: 1\ninclude: [team/instances.json]\ninstances:\n  desk:\n    kind: embedded\n    environment: local\n",
    ).unwrap();
    std::fs::create_dir(xdg.join("team")).unwrap();
    std::fs::write(
        xdg.join("team/instances.json"),
        r#"{"version":1,"instances":{"archive":{"kind":"embedded","environment":"local","dataDir":"old","storage":{"layout":"native"}}}}"#,
    ).unwrap();
    let list = |cmd: &mut Command| {
        let result = cmd.output().unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        serde_json::from_slice::<serde_json::Value>(&result.stdout).unwrap()["instances"].clone()
    };
    let rows = list(&mut command);
    let selected = p.join(".local/share/sparkles/workspaces/desk");
    assert_eq!(rows["desk"]["target"], selected.to_str().unwrap());
    assert_eq!(rows["archive"]["layout"], "native");
    assert_eq!(
        rows["archive"]["target"],
        xdg.join("team/old").to_str().unwrap()
    );
    assert!(!p.join(".local").exists());
    assert!(!p.join("Library").exists());
    let old = if cfg!(target_os = "macos") {
        p.join("Library/Application Support")
    } else {
        p.join(".local/share")
    }
    .join("io.github.kclejeune.sparkles/workspaces/desk");
    std::fs::create_dir_all(&old).unwrap();
    std::fs::write(old.join("sentinel"), "data").unwrap();
    let result = Command::new(BIN)
        .current_dir(p)
        .env("HOME", p)
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("XDG_DATA_HOME")
        .env_remove("SPARKLES_CONFIG")
        .env_remove("SPARKLES_SERVER")
        .args(["--profile", "desk", "query", "--dataset", "main", "ASK {}"])
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(!result.status.success());
    assert!(
        error.contains(old.to_str().unwrap()) && error.contains(selected.to_str().unwrap()),
        "{error}"
    );
    assert!(!selected.exists());
    assert_eq!(
        std::fs::read_to_string(old.join("sentinel")).unwrap(),
        "data"
    );

    for key in ["XDG_CONFIG_HOME", "XDG_DATA_HOME"] {
        let failure = command.env(key, "relative").output().unwrap();
        assert!(!failure.status.success());
        assert!(String::from_utf8_lossy(&failure.stderr).contains(key));
        command.env_remove(key);
    }
    let explicit = p.join("explicit.json");
    std::fs::write(&explicit, r#"{"version":1}"#).unwrap();
    assert_eq!(
        list(command.env("SPARKLES_CONFIG", &explicit)),
        serde_json::json!({})
    );
    assert_eq!(
        list(command.arg("--config").arg(&root))["desk"]["layout"],
        "native"
    );
}

#[test]
fn discovery_rejects_relative_overrides_without_managed_workspaces() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("sparkles.json");
    for config in [
        r#"{"version":1}"#,
        r#"{"version":1,"instances":{"qa":{"kind":"remote","environment":"staging","url":"https://example.org"}}}"#,
    ] {
        std::fs::write(&root, config).unwrap();
        for key in ["XDG_CONFIG_HOME", "XDG_DATA_HOME"] {
            let output = Command::new(BIN)
                .current_dir(home.path())
                .env("SPARKLES_CONFIG", &root)
                .env_remove("XDG_CONFIG_HOME")
                .env_remove("XDG_DATA_HOME")
                .env(key, "relative")
                .args(["instance", "list"])
                .output()
                .unwrap();
            let error = String::from_utf8_lossy(&output.stderr);
            assert!(!output.status.success());
            assert!(error.contains(key), "{error}");
        }
    }
    assert!(!home.path().join("relative").exists());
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

#[cfg(feature = "auth")]
fn remote_default(dir: &Path, url: &str) {
    std::fs::write(dir.join("root.yml"), format!(
        "version: 1\ndefaultInstance: qa\ninstances:\n  qa: {{kind: remote, environment: local, dataset: books, url: '{url}'}}\n"
    )).unwrap();
}

#[cfg(all(feature = "backup", feature = "auth"))]
#[test]
fn local_backup_delete_ignores_configured_and_ambient_servers() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    let probe = super::cli_update_support::HttpProbe::new(None);
    remote_default(p, &probe.url);
    for server in [None, Some("@qa")] {
        let out = run(
            p,
            server,
            &[
                "--config",
                "root.yml",
                "backup",
                "delete",
                "--repo",
                "local",
                "sample",
                "--yes",
                "--backup-config",
                "missing.toml",
            ],
        );
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(
            !out.status.success() && error.contains("missing.toml"),
            "{error}"
        );
    }
    assert!(probe.finish().is_empty());
}

#[cfg(feature = "auth")]
#[test]
fn stored_put_still_requires_an_explicit_target() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    let probe = super::cli_update_support::HttpProbe::new(None);
    remote_default(p, &probe.url);
    std::fs::write(p.join("ask.rq"), "ASK {}").unwrap();
    for server in [None, Some("@qa")] {
        let out = run(
            p,
            server,
            &[
                "--config", "root.yml", "graph", "stored", "put", "sample", "--query", "ask.rq",
            ],
        );
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(
            !out.status.success() && error.contains("give --loc DIR or --server"),
            "{error}"
        );
    }
    assert!(probe.finish().is_empty());
}

#[cfg(feature = "ontology")]
#[test]
fn ontology_chain_keeps_the_check_profile() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("x.ttl"),
        "<urn:x> a <http://www.w3.org/2002/07/owl#Ontology> .",
    )
    .unwrap();
    let out = run(
        dir.path(),
        None,
        &[
            "graph",
            "ontology",
            "reason",
            "--input",
            "x.ttl",
            "check",
            "--profile",
            "el",
        ],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("OWL 2 EL"));
}

#[cfg(feature = "auth")]
#[test]
fn token_grants_never_inherit_a_dataset_selector() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    let probe = super::cli_update_support::HttpProbe::new(Some(("200 OK", "{}")));
    remote_default(p, &probe.url);
    let args = [
        "--config", "root.yml", "auth", "token", "create", "--name", "probe", "--server", "@qa",
    ];
    for grants in [&[][..], &["--dataset", "wiki=read"]] {
        let out = run(p, None, &[&args[..], grants].concat());
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let requests = probe.finish();
    assert_eq!(requests.len(), 2);
    let body = |i: usize| serde_json::from_slice::<serde_json::Value>(&requests[i].body).unwrap();
    assert!(body(0).get("datasets").is_none());
    assert_eq!(body(1)["datasets"], serde_json::json!({"wiki":"read"}));
}

#[cfg(all(feature = "backup", feature = "auth"))]
#[test]
fn backup_insecure_allows_a_named_http_server_for_one_invocation() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    remote_default(p, "http://example.invalid");
    // Invalid repository names fail in the backup handler before any I/O.
    let args = [
        "--config", "root.yml", "backup", "list", "--server", "@qa", "--repo", "bad/name",
    ];
    let out = run(p, None, &[&args[..], &["--insecure"]].concat());
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(
        error.contains("expected a registered repository name"),
        "{error}"
    );
    let refused = run(p, None, &args);
    assert!(String::from_utf8_lossy(&refused.stderr).contains("requires HTTPS"));
}

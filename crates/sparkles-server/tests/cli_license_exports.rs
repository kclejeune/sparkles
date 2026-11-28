//! Licence checks at the CLI entry points.

#[cfg(feature = "auth")]
mod common;

use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_sparkles");

fn fixture(root: &Path) -> PathBuf {
    let db = root.join("databases").join("wiki");
    std::fs::create_dir_all(db.parent().unwrap()).unwrap();
    let dataset = sparkles::Dataset::open(&db).unwrap();
    dataset.update("INSERT DATA { <urn:public> <urn:p> 1 . GRAPH <urn:restricted> { <urn:private> <urn:p> 2 } GRAPH <urn:also-open> { <urn:public-too> <urn:p> 3 } }").unwrap();
    db
}

fn catalog(root: &Path, terms: &str) {
    let stamp = json!({"by": "test", "at": "2026-01-01T00:00:00Z"});
    let document = json!({
        "format": 1, "resources": [{
            "id": "vocabulary", "kind": "vocabulary", "title": "Licensed vocabulary",
            "graphs": [{"dataset": "wiki", "graph": "urn:restricted"}],
            "license": terms, "created": stamp, "modified": stamp,
        }]
    });
    std::fs::write(root.join("resources.json"), document.to_string()).unwrap();
}

fn run(db: &Path, command: &[&str], args: &[&str]) -> Output {
    Command::new(BIN)
        .env_remove("SPARKLES_SERVER")
        .args(command)
        .arg("--loc")
        .arg(db)
        .args(args)
        .output()
        .unwrap()
}

fn expect(output: &Output, success: bool, marker: Option<&str>) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.success(), success, "{stderr}");
    if let Some(marker) = marker {
        if success {
            assert_eq!(stderr.matches(marker).count(), 1, "{stderr}");
        } else {
            assert!(stderr.contains(marker), "{stderr}");
        }
    } else {
        assert!(!stderr.contains("license-policy-"), "{stderr}");
    }
}

#[cfg(feature = "auth")]
#[test]
fn remote_dump_tightens_the_server_policy_on_only_the_requested_graphs() {
    use std::time::{Duration, Instant};

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let db = fixture(root);
    catalog(root, "CC-BY-NC-4.0");
    let mut serve = common::serve();
    serve
        .arg("--data")
        .arg(root)
        .arg("--loc")
        .arg(format!("wiki={}", db.display()));
    let log = root.join("server.log");
    let (_server, port) = common::ServerProcess::start(&mut serve, &log);
    let url = format!("http://127.0.0.1:{port}");
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if client
            .get(format!("{url}/$/ready"))
            .send()
            .is_ok_and(|r| r.status().is_success())
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "server did not become ready; see {log:?}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let dump = |args: &[&str]| {
        Command::new(BIN)
            .env("HOME", root)
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env_remove("SPARKLES_TOKEN")
            .args(["dump", "--server", &url, "--dataset", "wiki"])
            .args(args)
            .output()
            .unwrap()
    };
    let warned = dump(&[]);
    expect(&warned, true, Some("license-policy-warning"));
    let blocked = dump(&[
        "--graph",
        "default",
        "--graph",
        "urn:restricted",
        "--license-policy",
        "enforce",
    ]);
    expect(&blocked, false, Some("licence policy"));
    assert!(blocked.stdout.is_empty());
    let allowed = dump(&[
        "--graph",
        "default",
        "--graph",
        "urn:also-open",
        "--license-policy",
        "enforce",
    ]);
    expect(&allowed, true, None);
    let data = String::from_utf8_lossy(&allowed.stdout);
    assert!(
        data.contains("urn:public>") && data.contains("urn:public-too>"),
        "{data}"
    );
    assert!(!data.contains("urn:private"));
}

#[test]
fn dump_and_git_check_licences_before_publishing() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let db = fixture(root);
    catalog(root, "CC-BY-NC-4.0");
    let warn = run(&db, &["dump"], &[]);
    expect(&warn, true, Some("license-policy-warning"));
    assert!(String::from_utf8_lossy(&warn.stdout).contains("urn:private"));
    let blocked = run(
        &db,
        &["dump"],
        &["--license-policy", "enforce", "--compress", "gzip"],
    );
    expect(&blocked, false, Some("license-policy-refused"));
    assert!(blocked.stdout.is_empty());
    let selected = run(
        &db,
        &["dump"],
        &["--license-policy", "enforce", "--graph", "default"],
    );
    expect(&selected, true, None);
    let data = String::from_utf8_lossy(&selected.stdout);
    assert!(data.contains("urn:public") && !data.contains("urn:private"));

    for subcommand in ["export", "write-tree"] {
        let out = root.join(subcommand);
        let args = ["--out", out.to_str().unwrap()];
        let mut enforce = args.to_vec();
        enforce.extend(["--license-policy", "enforce"]);
        let blocked = run(&db, &["git", subcommand], &enforce);
        expect(&blocked, false, Some("license-policy-refused"));
        assert!(
            !out.exists(),
            "the policy must run before output is created"
        );
        let warn = run(&db, &["git", subcommand], &args);
        expect(&warn, true, Some("license-policy-warning"));
        assert!(out.is_dir());
    }

    catalog(root, "CC-BY-4.0");
    expect(
        &run(&db, &["dump"], &["--license-policy", "enforce"]),
        true,
        None,
    );
    let out = root.join("allowed-git");
    expect(
        &run(
            &db,
            &["git", "export"],
            &[
                "--out",
                out.to_str().unwrap(),
                "--license-policy",
                "enforce",
            ],
        ),
        true,
        None,
    );
}

#[cfg(feature = "backup")]
#[test]
fn offline_repository_create_checks_licences_before_initializing_a_repository() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let db = fixture(root);
    catalog(root, "CC-BY-NC-4.0");
    let repo = root.join("repo");
    let url = url::Url::from_file_path(&repo).unwrap();
    let create = |name, policy| {
        run(
            &db,
            &["backup", "create"],
            &[
                "--repo",
                url.as_str(),
                "--name",
                name,
                "--license-policy",
                policy,
            ],
        )
    };
    let blocked = create("blocked", "enforce");
    expect(&blocked, false, Some("license-policy-refused"));
    assert!(!repo.exists());
    let warned = create("warned", "warn");
    expect(&warned, true, Some("license-policy-warning"));
    assert!(repo.join("sparkles-repo.json").is_file());
    catalog(root, "CC0-1.0");
    expect(&create("allowed", "enforce"), true, None);
}

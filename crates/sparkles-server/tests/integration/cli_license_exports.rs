//! Licence checks at the CLI entry points.

#[cfg(feature = "auth")]
use super::common;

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
        .arg("--store")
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
        .arg("--data-dir")
        .arg(root)
        .arg("--mount")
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
            .get(format!("{url}/api/v1/server/ready"))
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
        let args = ["--output", out.to_str().unwrap()];
        let mut enforce = args.to_vec();
        enforce.extend(["--license-policy", "enforce"]);
        let blocked = run(&db, &["branch", "git", subcommand], &enforce);
        expect(&blocked, false, Some("license-policy-refused"));
        assert!(
            !out.exists(),
            "the policy must run before output is created"
        );
        let warn = run(&db, &["branch", "git", subcommand], &args);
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
            &["branch", "git", "export"],
            &[
                "--output",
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

#[cfg(feature = "auth")]
mod source_replay {
    use super::*;
    use argon2::password_hash::PasswordHasher;
    use reqwest::blocking::{Client, Response};
    use sha2::{Digest, Sha256};
    use sparkles::store::Store;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::time::{Duration, Instant};

    const GRAPH: &str = "urn:replayed";
    const PUBLIC: &str = "urn:also-open";
    const PASSWORD: &str = "test-password";

    fn hex(bytes: &[u8]) -> String {
        use std::fmt::Write as _;
        let mut out = String::with_capacity(bytes.len() * 2);
        for b in bytes {
            write!(out, "{b:02x}").unwrap();
        }
        out
    }

    fn auth(root: &Path, branches: &[&str]) -> PathBuf {
        let params = argon2::Params::new(8, 1, 1, None).unwrap();
        let password =
            argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params)
                .hash_password(PASSWORD.as_bytes())
                .unwrap();
        let mut config = format!(
            r#"version = 1
[anonymous]
datasets = {{}}
[[users]]
name = "operator"
password = "{password}"
server = ["server-admin"]
[[users]]
name = "reader"
password = "{password}"
"#
        );
        if !branches.is_empty() {
            let branches_toml: Vec<String> = branches.iter().map(|b| format!("\"{b}\"")).collect();
            config.push_str(&format!(
                r#"[[users.grants]]
dataset = "wiki"
branches = [{}]
level = "read"
graphs = ["{PUBLIC}"]
"#,
                branches_toml.join(", ")
            ));
        }
        let path = root.join("auth.toml");
        std::fs::write(&path, config).unwrap();
        path
    }

    fn start(root: &Path, db: &Path, auth: &Path) -> (common::ServerProcess, String, Client) {
        let mut command = common::serve();
        command
            .arg("--data-dir")
            .arg(root)
            .arg("--mount")
            .arg(format!("wiki={}", db.display()))
            .args(["--outbound-allow-private", "--auth-config"])
            .arg(auth);
        let log = root.join("server.log");
        let (server, port) = common::ServerProcess::start(&mut command, &log);
        let url = format!("http://127.0.0.1:{port}");
        let client = Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            if client
                .get(format!("{url}/wiki/data?graph={PUBLIC}"))
                .basic_auth("operator", Some(PASSWORD))
                .send()
                .is_ok_and(|r| r.status().is_success())
            {
                return (server, url, client);
            }
            assert!(
                Instant::now() < deadline,
                "server did not open wiki; see {log:?}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn load(root: &Path, client: &Client, url: &str, id: &str, terms: &str) -> u64 {
        let body = format!("<urn:{id}> <urn:p> <urn:o> .\n");
        let digest = hex(&Sha256::digest(body.as_bytes()));
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let source = format!("http://{}/source.nt", listener.local_addr().unwrap());
        let serving = std::thread::spawn(move || {
            let (mut connection, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(&mut connection);
            loop {
                let mut line = String::new();
                assert!(reader.read_line(&mut line).unwrap() > 0);
                if line == "\r\n" {
                    break;
                }
            }
            write!(
                connection,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        });
        let register_body = serde_json::to_string(&json!({
            "id": id, "title": id, "kind": "source", "license": terms,
            "versions": [{"version": "1", "distributions": [{"url": source, "sha256": digest}]}]
        }))
        .unwrap();
        let register = client
            .post(format!("{url}/api/v1/server/catalog/resources"))
            .basic_auth("operator", Some(PASSWORD))
            .header("content-type", "application/json")
            .body(register_body)
            .send()
            .unwrap();
        assert_eq!(register.status(), 201, "{}", register.text().unwrap());
        if terms == "CC-BY-NC-4.0" {
            let credentials = root.join(".source-credentials");
            std::fs::create_dir_all(&credentials).unwrap();
            let key = hex(&Sha256::digest(source.as_bytes()));
            std::fs::write(credentials.join(format!("{key}.bearer")), "test-token").unwrap();
            let accepted = client
                .post(format!(
                    "{url}/api/v1/server/catalog/resources/{id}/acceptance"
                ))
                .basic_auth("operator", Some(PASSWORD))
                .send()
                .unwrap();
            assert!(
                accepted.status().is_success(),
                "{}",
                accepted.text().unwrap()
            );
        }
        let load_body = serde_json::to_string(&json!({
            "format": 1, "kind": "recipe",
            "inputs": [{"graph": GRAPH, "source": {"resource": id, "version": "1"}}]
        }))
        .unwrap();
        let loaded = client
            .post(format!("{url}/api/v1/datasets/wiki/catalog/load"))
            .basic_auth("operator", Some(PASSWORD))
            .header("content-type", "application/json")
            .body(load_body)
            .send()
            .unwrap();
        assert_eq!(loaded.status(), 200, "{}", loaded.text().unwrap());
        serving.join().unwrap();
        let loaded_json: serde_json::Value = serde_json::from_str(&loaded.text().unwrap()).unwrap();
        loaded_json["receipt"]["commit"]["seq"].as_u64().unwrap()
    }

    fn read(
        client: &Client,
        url: &str,
        dataset: &str,
        user: &str,
        graph: &str,
        enforce: bool,
    ) -> Response {
        let mut request = client
            .get(format!("{url}/{dataset}/data?graph={graph}"))
            .basic_auth(user, Some(PASSWORD));
        if enforce {
            request = request.header("Sparkles-License-Policy", "enforce");
        }
        request.send().unwrap()
    }

    fn assert_blocked(client: &Client, url: &str, dataset: &str) {
        let refused = read(client, url, dataset, "operator", GRAPH, true);
        let status = refused.status();
        let text = refused.text().unwrap();
        assert_eq!(status, 403, "{dataset}: {text}");
        let body: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(body["code"], "license-policy-refused");
        let warned = read(client, url, dataset, "operator", GRAPH, false);
        assert_eq!(warned.status(), 200);
        assert_eq!(
            warned.headers()["Sparkles-License-Warning"],
            "license-policy-warning"
        );
    }

    #[test]
    fn branch_replay_checks_later_source_loads_in_main_sequence_space() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let db = fixture(root);
        let auth = auth(root, &["merge", "pick"]);
        {
            let main = Store::open(&db, Default::default()).unwrap();
            for name in ["merge", "pick"] {
                main.create_branch(name, &Default::default()).unwrap();
                let branch = main.branch(name).unwrap();
                branch
                    .load(&[sparkles::io::Source::from_bytes(
                        b"<urn:edit> <urn:p> <urn:o> .".into(),
                        oxrdfio::RdfFormat::NTriples,
                        None,
                    )])
                    .unwrap();
            }
            for i in 0..4 {
                main.load(&[sparkles::io::Source::from_bytes(
                    format!("<urn:advance{i}> <urn:p> <urn:o> .").into_bytes(),
                    oxrdfio::RdfFormat::NTriples,
                    None,
                )])
                .unwrap();
            }
        }
        let (server, url, client) = start(root, &db, &auth);
        let load_commit = load(root, &client, &url, "restricted", "CC-BY-NC-4.0");
        drop(server);
        {
            let main = Store::open(&db, Default::default()).unwrap();
            main.merge("main", "merge", &Default::default()).unwrap();
            main.cherry_pick("main", load_commit, "pick", &Default::default())
                .unwrap();
            for (name, kind) in [
                ("merge", sparkles::commit::CommitKind::Merge),
                ("pick", sparkles::commit::CommitKind::CherryPick),
            ] {
                let head = main.branch(name).unwrap().head_commit();
                assert_eq!(head.kind, kind);
                assert!(head.seq < load_commit);
            }
        }
        let (server, url, client) = start(root, &db, &auth);
        for branch in ["merge", "pick"] {
            let dataset = format!("wiki@{branch}");
            assert_blocked(&client, &url, &dataset);
            for enforce in [false, true] {
                let public = read(&client, &url, &dataset, "reader", PUBLIC, enforce);
                assert_eq!(
                    public.status(),
                    200,
                    "{dataset}: {}",
                    public.text().unwrap()
                );
                assert!(!public.headers().contains_key("Sparkles-License-Warning"));
            }
            let hidden = read(&client, &url, &dataset, "reader", GRAPH, true);
            assert_eq!(hidden.status(), 404);
        }
        drop(server);
        let out = root.join("git");
        for branch in ["merge", "pick"] {
            let result = run(
                &db,
                &["branch", "git", "export"],
                &[
                    "--branch",
                    branch,
                    "--output",
                    out.to_str().unwrap(),
                    "--mode",
                    "squash",
                    "--license-policy",
                    "enforce",
                ],
            );
            expect(&result, false, Some("license-policy-refused"));
            assert!(!out.exists());
        }
    }

    #[test]
    fn permissive_load_becomes_unknown_after_break_until_reloaded() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let db = fixture(root);
        let auth = auth(root, &["edit"]);
        let (server, url, client) = start(root, &db, &auth);
        let _seq = load(root, &client, &url, "open-initial", "CC0-1.0");
        let ok = read(&client, &url, "wiki", "operator", GRAPH, true);
        assert_eq!(ok.status(), 200, "{}", ok.text().unwrap());
        assert!(!ok.headers().contains_key("Sparkles-License-Warning"));
        drop(server);

        {
            let main = Store::open(&db, Default::default()).unwrap();
            main.create_branch("edit", &Default::default()).unwrap();
            let edit = main.branch("edit").unwrap();
            edit.load(&[sparkles::io::Source::from_bytes(
                format!("<{GRAPH}> {{ <urn:extra> <urn:p> <urn:o> . }}").into_bytes(),
                oxrdfio::RdfFormat::TriG,
                None,
            )])
            .unwrap();
            main.merge("edit", "main", &Default::default()).unwrap();
            assert_eq!(main.head_commit().kind, sparkles::commit::CommitKind::Merge);
        }

        let (server, url, client) = start(root, &db, &auth);
        assert_blocked(&client, &url, "wiki");
        let _settled = load(root, &client, &url, "open-reload", "CC0-1.0");
        let settled = read(&client, &url, "wiki", "operator", GRAPH, true);
        assert_eq!(settled.status(), 200, "{}", settled.text().unwrap());
        assert!(!settled.headers().contains_key("Sparkles-License-Warning"));
        drop(server);

        {
            let main = Store::open(&db, Default::default()).unwrap();
            let edit = main.branch("edit").unwrap();
            edit.load(&[sparkles::io::Source::from_bytes(
                format!("<{GRAPH}> {{ <urn:extra2> <urn:p> <urn:o> . }}").into_bytes(),
                oxrdfio::RdfFormat::TriG,
                None,
            )])
            .unwrap();
            main.cherry_pick("edit", edit.head_commit().seq, "main", &Default::default())
                .unwrap();
            assert_eq!(
                main.head_commit().kind,
                sparkles::commit::CommitKind::CherryPick
            );
        }

        let (server, url, client) = start(root, &db, &auth);
        assert_blocked(&client, &url, "wiki");
        let _settled2 = load(root, &client, &url, "open-reload-2", "CC0-1.0");
        let settled2 = read(&client, &url, "wiki", "operator", GRAPH, true);
        assert_eq!(settled2.status(), 200, "{}", settled2.text().unwrap());
        assert!(!settled2.headers().contains_key("Sparkles-License-Warning"));
        drop(server);
    }

    #[test]
    fn unreadable_manifest_fails_closed_until_a_newer_load_settles_the_graph() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let db = fixture(root);
        let auth = auth(root, &[]);
        let (server, url, client) = start(root, &db, &auth);
        let _older = load(root, &client, &url, "open-first", "CC0-1.0");
        let damaged = load(root, &client, &url, "restricted-second", "CC-BY-NC-4.0");
        drop(server);

        let sidecar = db.join("source-manifests").join(format!("{damaged}.json"));
        std::fs::write(&sidecar, b"corrupted").unwrap();

        let (server, url, client) = start(root, &db, &auth);
        assert_blocked(&client, &url, "wiki");
        // A newer verified permissive load settles GRAPH before the walk reaches the damaged sidecar.
        let _newer = load(root, &client, &url, "open-third", "CC0-1.0");
        let settled = read(&client, &url, "wiki", "operator", GRAPH, true);
        assert_eq!(settled.status(), 200, "{}", settled.text().unwrap());
        assert!(!settled.headers().contains_key("Sparkles-License-Warning"));
        drop(server);
    }

    #[test]
    fn branch_ff_replay_checks_later_source_loads_in_main_sequence_space() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let db = fixture(root);
        let auth = auth(root, &["replay"]);
        {
            let main = Store::open(&db, Default::default()).unwrap();
            main.create_branch("replay", &Default::default()).unwrap();
        }
        let (server, url, client) = start(root, &db, &auth);
        let _load_commit = load(root, &client, &url, "restricted", "CC-BY-NC-4.0");
        let replayed = client
            .post(format!("{url}/api/v1/datasets/wiki/merge"))
            .basic_auth("operator", Some(PASSWORD))
            .header("content-type", "application/json")
            .body(r#"{"source":"main","target":"replay","ff":"replay"}"#)
            .send()
            .unwrap();
        assert_eq!(replayed.status(), 200, "{}", replayed.text().unwrap());
        assert_blocked(&client, &url, "wiki@replay");
        for enforce in [false, true] {
            let public = read(&client, &url, "wiki@replay", "reader", PUBLIC, enforce);
            assert_eq!(public.status(), 200, "{}", public.text().unwrap());
            assert!(!public.headers().contains_key("Sparkles-License-Warning"));
        }
        let hidden = read(&client, &url, "wiki@replay", "reader", GRAPH, true);
        assert_eq!(hidden.status(), 404);
        drop(server);

        let out = root.join("git");
        let result = run(
            &db,
            &["branch", "git", "export"],
            &[
                "--branch",
                "replay",
                "--output",
                out.to_str().unwrap(),
                "--mode",
                "squash",
                "--license-policy",
                "enforce",
            ],
        );
        expect(&result, false, Some("license-policy-refused"));
        assert!(!out.exists());
    }
}

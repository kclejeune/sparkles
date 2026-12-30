//! Update target preflight and ordinary update compatibility.

use super::cli_update_support as support;

use support::{HttpProbe, expect, run};

const INSERT: &str = "INSERT DATA { <urn:a> <urn:p> 1 }";

#[test]
fn dual_targets_refuse_before_reading_a_file_or_connecting() {
    let dir = tempfile::tempdir().unwrap();
    let server = HttpProbe::new(None);
    let output = run(
        dir.path(),
        None,
        &[
            "update",
            "--store",
            "missing-db",
            "--server",
            &server.url,
            "--dataset",
            "ds",
            "--file",
            "missing.rq",
        ],
    );
    let stderr = expect(&output, 2);
    assert!(
        stderr.contains("--store") && stderr.contains("--server"),
        "{stderr}"
    );
    assert!(output.stdout.is_empty());
    assert!(!dir.path().join("missing-db").exists());
    assert!(server.finish().is_empty());
}

#[test]
fn saved_login_is_not_an_update_target() {
    let dir = tempfile::tempdir().unwrap();
    let server = HttpProbe::new(None);
    let config = dir.path().join("config/sparkles");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(
        config.join("credentials.toml"),
        format!(
            "default_server = \"{}\"\n[servers.\"{}\"]\ntoken = \"unused\"\n",
            server.url, server.url
        ),
    )
    .unwrap();

    let output = run(dir.path(), None, &["update", "--file", "missing.rq"]);
    let stderr = expect(&output, 2);
    assert!(
        stderr.contains("--store") && stderr.contains("--server"),
        "{stderr}"
    );
    assert!(!stderr.contains("credentials.toml"), "{stderr}");
    assert!(output.stdout.is_empty());
    assert!(server.finish().is_empty());
}

#[test]
fn remote_missing_dataset_has_the_ordinary_error_status() {
    let dir = tempfile::tempdir().unwrap();
    let server = HttpProbe::new(None);
    let output = run(
        dir.path(),
        Some(&server.url),
        &["update", "--file", "missing.rq"],
    );
    assert!(expect(&output, 1).contains("--dataset NAME is required with --server"));
    assert!(output.stdout.is_empty());
    assert!(server.finish().is_empty());
}

#[test]
fn ordinary_local_update_keeps_its_stderr_receipt() {
    let dir = tempfile::tempdir().unwrap();
    let output = run(
        dir.path(),
        None,
        &["update", "--create", "--store", "db", INSERT],
    );
    let stderr = expect(&output, 0);
    assert!(output.stdout.is_empty());
    let millis = stderr
        .strip_prefix("db @ main · inserted 1 · deleted 0 · commit 1 · ")
        .and_then(|line| line.strip_suffix(" ms\n"))
        .unwrap_or_else(|| panic!("{stderr}"));
    assert!(millis.parse::<f64>().unwrap() >= 0.0);
}

#[cfg(feature = "auth")]
#[test]
fn ordinary_remote_update_keeps_its_wire_and_output_contract() {
    let dir = tempfile::tempdir().unwrap();
    let ambient = HttpProbe::new(None);
    let body = "{ \"inserted\" : 1 }\n";
    let selected = HttpProbe::new(Some(("200 OK", body)));
    let output = run(
        dir.path(),
        Some(&ambient.url),
        &[
            "update",
            "--server",
            &selected.url,
            "--dataset",
            "ds",
            "--branch",
            "review",
            INSERT,
        ],
    );
    assert!(expect(&output, 0).contains("/ds @ review"));
    assert_eq!(output.stdout, format!("{body}\n").as_bytes());
    assert!(ambient.finish().is_empty());
    let requests = selected.finish();
    let [request] = requests.as_slice() else {
        panic!("{requests:?}");
    };
    assert_eq!(
        request.line,
        "POST /api/v1/datasets/ds/update?branch=review HTTP/1.1\r\n"
    );
    assert!(
        request
            .headers
            .iter()
            .any(|h| h == "content-type: application/sparql-update")
    );
    assert!(
        request
            .headers
            .iter()
            .any(|h| h == "accept: application/json")
    );
    assert_eq!(request.body, INSERT.as_bytes());

    let selected = HttpProbe::new(Some((
        "422 Unprocessable Entity",
        r#"{"error":"guard refused"}"#,
    )));
    let output = run(
        dir.path(),
        Some(&selected.url),
        &["update", "--dataset", "ds@review", INSERT],
    );
    assert!(expect(&output, 1).contains("422 Unprocessable Entity: guard refused"));
    assert!(output.stdout.is_empty());
    let requests = selected.finish();
    let [request] = requests.as_slice() else {
        panic!("{requests:?}");
    };
    assert_eq!(
        request.line,
        "POST /api/v1/datasets/ds/update?branch=review HTTP/1.1\r\n"
    );
    assert_eq!(request.body, INSERT.as_bytes());
}

#[cfg(feature = "auth")]
#[test]
fn remote_branch_qualifiers_select_one_branch() {
    let dir = tempfile::tempdir().unwrap();
    let server = HttpProbe::new(None);
    let output = run(
        dir.path(),
        Some(&server.url),
        &[
            "update",
            "--dataset",
            "ds@review",
            "--branch",
            "other",
            "--file",
            "missing.rq",
        ],
    );
    assert!(expect(&output, 2).contains("--dataset and --branch"));
    assert!(output.stdout.is_empty());
    assert!(server.finish().is_empty());

    for branch in ["review", "main"] {
        let server = HttpProbe::new(Some(("200 OK", "{}")));
        let output = run(
            dir.path(),
            Some(&server.url),
            &[
                "update",
                "--dataset",
                "ds@review",
                "--branch",
                branch,
                INSERT,
            ],
        );
        if branch == "main" {
            assert!(expect(&output, 2).contains("--dataset and --branch"));
            assert!(server.finish().is_empty());
            continue;
        }
        expect(&output, 0);
        let requests = server.finish();
        let [request] = requests.as_slice() else {
            panic!("{requests:?}");
        };
        assert_eq!(
            request.line,
            "POST /api/v1/datasets/ds/update?branch=review HTTP/1.1\r\n"
        );
    }
}

#[cfg(not(feature = "auth"))]
#[test]
fn remote_feature_refusal_precedes_reading_the_update_file() {
    let dir = tempfile::tempdir().unwrap();
    let server = HttpProbe::new(None);
    let output = run(
        dir.path(),
        Some(&server.url),
        &["update", "--dataset", "ds", "--file", "missing.rq"],
    );
    assert!(expect(&output, 1).contains("built without the remote client"));
    assert!(output.stdout.is_empty());
    assert!(server.finish().is_empty());
}

#[test]
fn instance_selection_failures_never_send_an_update() {
    let dir = tempfile::tempdir().unwrap();
    let server = HttpProbe::new(None);
    let p = dir.path();
    std::fs::write(
        p.join("root.json"),
        serde_json::json!({"version":1,"defaultInstance":"qa","instances":{
            "qa":{"kind":"remote","environment":"prod","url":server.url,"dataset":"books"},
            "desk":{"kind":"embedded","environment":"local"}
        }})
        .to_string(),
    )
    .unwrap();
    for extra in [
        &["--server", "@desk"][..],
        &["--server", "@unknown"],
        &["--profile", "qa", "--store", "db"],
        &["--profile", "desk", "--server", "@qa"],
        &[
            "--server",
            "@qa",
            "--dataset",
            "ds@review",
            "--branch",
            "main",
        ],
    ] {
        let output = run(
            p,
            Some(&server.url),
            &[&["update", "--config", "root.json"][..], extra, &[INSERT]].concat(),
        );
        assert!(!output.status.success(), "{extra:?}");
        assert!(output.stdout.is_empty());
    }
    let bare = run(p, None, &["update", "--config", "root.json", INSERT]);
    assert!(!bare.status.success());
    assert!(!p.join("db").exists());
    assert!(server.finish().is_empty());
}

#[cfg(feature = "auth")]
#[test]
fn explicit_update_profile_selects_only_its_dataset_and_branch() {
    let dir = tempfile::tempdir().unwrap();
    let server = HttpProbe::new(Some(("200 OK", r#"{"inserted":1}"#)));
    let p = dir.path();
    std::fs::write(p.join("root.yml"),format!("version: 1\ninstances:\n  qa: {{kind: remote, environment: staging, dataset: books, url: '{}'}}\n",server.url)).unwrap();
    for flags in [&["--profile=qa"][..], &["--server", "@qa"]] {
        let output = run(
            p,
            Some("invalid://ambient"),
            &[
                &["update", "--config=root.yml", "--branch", "review"][..],
                flags,
                &[INSERT],
            ]
            .concat(),
        );
        expect(&output, 0);
    }
    let requests = server.finish();
    assert_eq!(requests.len(), 2);
    assert!(
        requests
            .iter()
            .all(|r| r.line == "POST /api/v1/datasets/books/update?branch=review HTTP/1.1\r\n")
    );
}

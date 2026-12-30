//! Exercise target selection through the query process, including its HTTP routes.

use super::cli_update_support as support;

use serde_json::Value;
use support::{HttpProbe, expect, run};

const ASK: &str = "ASK { <urn:a> <urn:p> 1 }";

fn assert_ask(output: &std::process::Output, answer: bool) {
    assert_eq!(expect(output, 0), "");
    let payload: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(payload["boolean"].as_bool(), Some(answer));
}

#[test]
fn catalog_selection_keeps_an_ambient_server_out_of_reads_and_writes() {
    let dir = tempfile::tempdir().unwrap();
    let server = HttpProbe::new(None);
    expect(
        &run(
            dir.path(),
            None,
            &["dataset", "create", "--data-dir", "catalog", "books"],
        ),
        0,
    );
    let invoke = |args: &[&str]| run(dir.path(), Some(&server.url), args);
    expect(
        &invoke(&[
            "update",
            "--dataset=books",
            "--data-dir=catalog",
            "INSERT DATA { <urn:a> <urn:p> 1 }",
        ]),
        0,
    );
    assert_ask(
        &invoke(&[
            "query",
            "--data-dir",
            "catalog",
            "--dataset",
            "books",
            "--format=json",
            ASK,
        ]),
        true,
    );
    let missing = invoke(&["query", "--data-dir", "catalog", "--dataset", "other", ASK]);
    assert!(expect(&missing, 1).contains("no such persistent dataset"));
    assert!(server.finish().is_empty());
}

#[test]
fn local_query_uses_the_selected_branch_and_ignores_the_ambient_server() {
    let dir = tempfile::tempdir().unwrap();
    let server = HttpProbe::new(None);
    let run = |args: &[&str]| run(dir.path(), Some(&server.url), args);
    expect(
        &run(&[
            "update",
            "--create",
            "--store",
            "db",
            "INSERT DATA { <urn:b> <urn:p> 1 }",
        ]),
        0,
    );
    expect(
        &support::run(
            dir.path(),
            None,
            &["branch", "create", "--store", "db", "review"],
        ),
        0,
    );
    expect(
        &run(&[
            "update",
            "--store",
            "db",
            "--branch",
            "review",
            "INSERT DATA { <urn:a> <urn:p> 1 }",
        ]),
        0,
    );
    assert_ask(
        &run(&["query", "--store", "db", "--format", "json", ASK]),
        false,
    );
    assert_ask(
        &run(&[
            "query", "--store", "db", "--branch", "review", "--format", "json", ASK,
        ]),
        true,
    );
    assert!(server.finish().is_empty());
}

#[test]
fn repeated_jena_data_uses_both_files_and_a_single_query_source() {
    let dir = tempfile::tempdir().unwrap();
    let server = HttpProbe::new(None);
    std::fs::write(dir.path().join("one.ttl"), "<urn:a> <urn:p> 1 .").unwrap();
    std::fs::write(dir.path().join("two.nt"), "<urn:b> <urn:p> <urn:c> .").unwrap();
    std::fs::write(
        dir.path().join("ask.rq"),
        "ASK { <urn:a> <urn:p> 1 . <urn:b> <urn:p> <urn:c> }",
    )
    .unwrap();
    let output = run(
        dir.path(),
        Some(&server.url),
        &[
            "query", "--input", "one.ttl", "--input", "two.nt", "--branch", "main", "--format",
            "json", "--file", "ask.rq",
        ],
    );
    assert_ask(&output, true);
    assert!(server.finish().is_empty());
}

#[test]
fn bare_query_uses_empty_memory_even_with_a_saved_login() {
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
    assert_ask(
        &run(dir.path(), None, &["query", "--format", "json", ASK]),
        false,
    );
    assert!(server.finish().is_empty());
}

#[test]
fn missing_remote_dataset_precedes_query_input() {
    let dir = tempfile::tempdir().unwrap();
    let server = HttpProbe::new(None);
    let output = run(
        dir.path(),
        Some(&server.url),
        &["query", "--file", "missing.rq"],
    );
    assert_eq!(
        expect(&output, 1),
        "Error: --dataset NAME is required with --server\n"
    );
    assert!(output.stdout.is_empty());
    assert!(server.finish().is_empty());
}

#[test]
fn non_main_memory_branch_precedes_query_and_data_input() {
    let dir = tempfile::tempdir().unwrap();
    let server = HttpProbe::new(None);
    let output = run(
        dir.path(),
        Some(&server.url),
        &[
            "query",
            "--input",
            "missing.ttl",
            "--branch",
            "review",
            "--file",
            "missing.rq",
        ],
    );
    assert_eq!(
        expect(&output, 1),
        "Error: --branch needs a database (--store)\n"
    );
    assert!(output.stdout.is_empty());
    assert!(server.finish().is_empty());
}

#[cfg(feature = "auth")]
#[test]
fn normal_remote_query_keeps_wire_parameters_and_raw_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let ambient = HttpProbe::new(None);
    let body = "{ \"boolean\": false }\n";
    let selected = HttpProbe::new(Some(("200 OK", body)));
    std::fs::write(dir.path().join("ask.rq"), ASK).unwrap();
    let output = run(
        dir.path(),
        Some(&ambient.url),
        &[
            "query",
            "--server",
            &selected.url,
            "--dataset",
            "ds",
            "--branch",
            "review",
            "--format",
            "json",
            "--timeout",
            "2.5",
            "--execution",
            "streaming",
            "--describe",
            "cbd",
            "--describe-labels",
            "--describe-reifiers",
            "--describe-max-triples",
            "7",
            "--describe-max-depth",
            "3",
            "--aggregate-errors",
            "spec",
            "--reasoning",
            "demand",
            "--profile",
            "rdfs-simple",
            "--max-derived",
            "9",
            "--file",
            "ask.rq",
        ],
    );
    assert_eq!(expect(&output, 0), "");
    assert_eq!(output.stdout, body.as_bytes());
    assert!(ambient.finish().is_empty());
    let requests = selected.finish();
    let [request] = requests.as_slice() else {
        panic!("{requests:?}");
    };
    assert_eq!(
        request.line,
        concat!(
            "POST /api/v1/datasets/ds/sparql?branch=review&timeout=2.5&execution=streaming&describe=cbd",
            "&describe-labels=true&describe-reifiers=true&describe-max-triples=7",
            "&aggregate-errors=spec&describe-max-depth=3&reasoning=demand",
            "&reasoningProfile=rdfs-simple&maxDerived=9 HTTP/1.1\r\n",
        )
    );
    assert!(
        request
            .headers
            .iter()
            .any(|h| h == "content-type: application/sparql-query")
    );
    assert!(
        request
            .headers
            .iter()
            .any(|h| h == "accept: application/sparql-results+json, application/ld+json;q=0.9")
    );
    assert_eq!(request.body, ASK.as_bytes());
}

#[cfg(feature = "auth")]
#[test]
fn ambient_live_query_keeps_the_sse_route_and_json_lines() {
    let dir = tempfile::tempdir().unwrap();
    let server = HttpProbe::with_content_type(
        Some((
            "200 OK",
            "event: snapshot\ndata: {\"commit\":1,\"value\":true}\n\n",
        )),
        "text/event-stream",
    );
    let output = run(
        dir.path(),
        Some(&server.url),
        &[
            "query",
            "--live",
            "--dataset",
            "ds@review",
            "--format",
            "json",
            "ASK {}",
        ],
    );
    assert_eq!(expect(&output, 0), "");
    assert!(output.stdout.ends_with(b"\n"));
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        serde_json::json!({"commit": 1, "event": "snapshot", "value": true}),
    );
    let requests = server.finish();
    let [request] = requests.as_slice() else {
        panic!("{requests:?}");
    };
    assert_eq!(
        request.line,
        "GET /api/v1/datasets/ds%40review/live?query=ASK+%7B%7D HTTP/1.1\r\n"
    );
    assert!(
        request
            .headers
            .iter()
            .any(|h| h == "accept: text/event-stream")
    );
    assert!(request.body.is_empty());
}

#[cfg(feature = "auth")]
#[test]
fn invalid_remote_url_and_path_specific_options_precede_input_and_credentials() {
    let dir = tempfile::tempdir().unwrap();
    let server = HttpProbe::new(None);
    let config = dir.path().join("config/sparkles");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(config.join("credentials.toml"), "[invalid").unwrap();

    let invalid = run(
        dir.path(),
        None,
        &[
            "query",
            "--server",
            "bad://USER:SECRET@remote/?token=secret",
            "--dataset",
            "ds",
            "--file",
            "missing.rq",
        ],
    );
    assert_eq!(
        expect(&invalid, 1),
        "Error: invalid or disallowed --server URL\n"
    );
    assert!(invalid.stdout.is_empty());

    for (flag, value, diagnostic) in [
        (
            "--rules",
            "missing.rules",
            "--rules needs a local database (--loc or --data), not --server",
        ),
        ("--format", "unknown", "unknown result format 'unknown'"),
    ] {
        let output = run(
            dir.path(),
            Some(&server.url),
            &[
                "query",
                "--dataset",
                "ds",
                flag,
                value,
                "--file",
                "missing.rq",
            ],
        );
        assert_eq!(expect(&output, 1), format!("Error: {diagnostic}\n"));
        assert!(output.stdout.is_empty());
    }
    assert!(server.finish().is_empty());
}

#[cfg(not(feature = "auth"))]
#[test]
fn reduced_build_refuses_normal_and_live_remote_before_query_input() {
    let dir = tempfile::tempdir().unwrap();
    let server = HttpProbe::new(None);
    for mode in [&[][..], &["--live"][..]] {
        let args = [
            &["query", "--dataset", "ds", "--file", "missing.rq"][..],
            mode,
        ]
        .concat();
        let output = run(dir.path(), Some(&server.url), &args);
        assert_eq!(
            expect(&output, 1),
            "Error: --server: built without the remote client (cargo feature \"auth\")\n"
        );
        assert!(output.stdout.is_empty());
    }
    assert!(server.finish().is_empty());
}

fn assert_query_usage(output: &std::process::Output, message: &str) {
    assert_eq!(
        expect(output, 2),
        format!(
            "error: {message}\n\nUsage: sparkles query [OPTIONS] [TEXT]\n\nFor more information, try '--help'.\n"
        )
    );
    assert!(output.stdout.is_empty());
}

#[test]
fn conflicting_explicit_query_targets_refuse_before_input_store_or_http() {
    let dir = tempfile::tempdir().unwrap();
    let server = HttpProbe::new(None);
    for (first, second) in [
        (
            &["--store", "missing-db"][..],
            &["--input", "missing.ttl"][..],
        ),
        (
            &["--store", "missing-db"],
            &["--server", &server.url, "--dataset", "ds"],
        ),
        (&["--store", "missing-db"], &["--dataset", "ds"]),
        (&["--store", "missing-db"], &["--insecure-http"]),
        (
            &["--input", "missing.ttl"],
            &["--server", &server.url, "--dataset", "ds"],
        ),
        (&["--input", "missing.ttl"], &["--dataset", "ds"]),
        (&["--input", "missing.ttl"], &["--insecure-http"]),
    ] {
        let args = [&["query", "--file", "missing.rq"][..], first, second].concat();
        assert_query_usage(
            &run(dir.path(), Some(&server.url), &args),
            "choose one query target: --store PATH, --input FILE, --data-dir DIR --dataset NAME, --endpoint URL or --server URL --dataset NAME",
        );
    }
    assert!(!dir.path().join("missing-db").exists());
    assert!(server.finish().is_empty());
}

#[test]
fn dangling_remote_query_options_refuse_before_input() {
    let dir = tempfile::tempdir().unwrap();
    for options in [&["--dataset", "ds"][..], &["--insecure-http"][..]] {
        let args = [&["query", "--file", "missing.rq"][..], options].concat();
        assert_query_usage(
            &run(dir.path(), None, &args),
            "remote query options require --server URL or SPARKLES_SERVER, with --dataset NAME",
        );
    }
}

#[test]
fn conflicting_remote_branches_refuse_before_input_or_http() {
    let dir = tempfile::tempdir().unwrap();
    let server = HttpProbe::new(None);
    for (mode, branch) in [(&[][..], "other"), (&["--live"][..], "main")] {
        let args = [
            &[
                "query",
                "--dataset",
                "ds@review",
                "--branch",
                branch,
                "--file",
                "missing.rq",
            ][..],
            mode,
        ]
        .concat();
        assert_query_usage(
            &run(dir.path(), Some(&server.url), &args),
            "--dataset and --branch select different branches",
        );
    }
    assert!(server.finish().is_empty());
}

#[cfg(feature = "auth")]
#[test]
fn matching_remote_branch_selectors_use_one_qualified_path() {
    let dir = tempfile::tempdir().unwrap();
    let server = HttpProbe::new(Some(("200 OK", r#"{"boolean":false}"#)));
    let output = run(
        dir.path(),
        Some(&server.url),
        &[
            "query",
            "--dataset",
            "ds@review",
            "--branch",
            "review",
            "--format",
            "json",
            ASK,
        ],
    );
    assert_ask(&output, false);
    let requests = server.finish();
    let [request] = requests.as_slice() else {
        panic!("{requests:?}");
    };
    assert_eq!(
        request.line,
        "POST /api/v1/datasets/ds/sparql?branch=review HTTP/1.1\r\n"
    );
    assert_eq!(request.body, ASK.as_bytes());
}

#[cfg(feature = "auth")]
#[test]
fn remote_query_refuses_explicit_local_options_even_at_their_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let server = HttpProbe::new(None);
    for options in [
        &["--at", "head"][..],
        &["--time"],
        &["--rdfs", "missing.ttl"],
        &["--rdfs-graph", "default"],
        &["--memory-mb", "0"],
        &["--outbound-allow-private"],
        &["--outbound-block-private"],
        &["--outbound-allow", "localhost"],
        &["--outbound-timeout", "60"],
        &["--outbound-max-mb", "256"],
        &["--outbound-request-max-mb", "1"],
        &["--outbound-request-timeout", "1"],
        &["--service-bulk-size", "10"],
        &["--service-bulk-max", "100"],
        &["--service-parallel-max", "4"],
    ] {
        let args = [
            &["query", "--dataset", "ds", "--file", "missing.rq"][..],
            options,
        ]
        .concat();
        assert_query_usage(
            &run(dir.path(), Some(&server.url), &args),
            &format!("{} cannot be used for a remote query", options[0]),
        );
    }
    // A global flag is explicit on the query when placed before its command name.
    assert_query_usage(
        &run(
            dir.path(),
            Some(&server.url),
            &[
                "--no-validate",
                "query",
                "--dataset",
                "ds",
                "--file",
                "missing.rq",
            ],
        ),
        "--no-validate cannot be used for a remote query",
    );
    assert!(server.finish().is_empty());
}

#[cfg(feature = "auth")]
#[test]
fn a_remote_read_receipt_goes_to_standard_error() {
    let dir = tempfile::tempdir().unwrap();
    let body = "{ \"boolean\": true }\n";
    let query = |content_type: &'static str| {
        let server = HttpProbe::with_content_type(Some(("200 OK", body)), content_type);
        let args = ["query", "--dataset", "ds", "--format", "json", "--receipt"];
        let output = run(dir.path(), Some(&server.url), &[&args[..], &[ASK]].concat());
        let requests = server.finish();
        assert_eq!(requests.len(), 1);
        assert_eq!(
            requests[0].line,
            "POST /api/v1/datasets/ds/sparql?receipt=true HTTP/1.1\r\n"
        );
        assert_eq!(output.stdout, body.as_bytes());
        expect(&output, 0).to_string()
    };
    // the probe writes the media type as it is, so it can carry another header
    assert_eq!(
        query("application/json\r\nSparkles-Read-Receipt: {\"version\":1}"),
        "{\"version\":1}\n"
    );
    assert!(query("application/json").starts_with("no read receipt"));
}

#[test]
fn a_read_receipt_needs_a_server() {
    let dir = tempfile::tempdir().unwrap();
    let output = run(dir.path(), None, &["query", "--receipt", ASK]);
    assert_eq!(expect(&output, 1), "Error: --receipt requires --server\n");
}

#[cfg(feature = "auth")]
#[test]
fn live_query_refuses_options_only_used_by_normal_queries() {
    let dir = tempfile::tempdir().unwrap();
    let server = HttpProbe::new(None);
    for options in [
        &["--timeout", "1"][..],
        &["--execution", "auto"],
        &["--receipt"],
        &["--reasoning", "materialized"],
        &["--profile", "rdfs"],
        &["--rules", "missing.rules"],
        &["--max-derived", "0"],
        &["--describe", "cbd"],
        &["--describe-labels"],
        &["--describe-reifiers"],
        &["--describe-max-triples", "1"],
        &["--describe-max-depth", "1"],
        &["--aggregate-errors", "jena"],
        &["--memory-mb", "0"],
    ] {
        let args = [
            &["query", "--live", "--dataset", "ds", "--file", "missing.rq"][..],
            options,
        ]
        .concat();
        assert_query_usage(
            &run(dir.path(), Some(&server.url), &args),
            &format!("{} cannot be used for a live query", options[0]),
        );
    }
    assert!(server.finish().is_empty());
}

#[cfg(feature = "auth")]
#[test]
fn dataset_default_applies_only_to_remote_dataset_commands() {
    let dir = tempfile::tempdir().unwrap();
    let probe = HttpProbe::new(Some(("200 OK", r#"{"boolean":false}"#)));
    let invoke = |args: &[&str]| {
        std::process::Command::new(env!("CARGO_BIN_EXE_sparkles"))
            .current_dir(dir.path())
            .env("XDG_CONFIG_HOME", dir.path().join("config"))
            .env("RUST_LOG", "off")
            .env("NO_PROXY", "*")
            .env_remove("SPARKLES_TOKEN")
            .env("SPARKLES_SERVER", &probe.url)
            .env("SPARKLES_DATASET", "ambient")
            .args(args)
            .output()
            .unwrap()
    };
    assert_ask(&invoke(&["query", "--format", "json", ASK]), false);
    assert_ask(
        &invoke(&["query", "--dataset", "explicit", "--format", "json", ASK]),
        false,
    );
    expect(
        &invoke(&[
            "update",
            "--create",
            "--store",
            "db",
            "INSERT DATA { <urn:a> <urn:p> 1 }",
        ]),
        0,
    );
    assert_ask(
        &invoke(&["query", "--store", "db", "--format", "json", ASK]),
        true,
    );
    let requests = probe.finish();
    assert_eq!(requests.len(), 2);
    for (request, name) in requests.iter().zip(["ambient", "explicit"]) {
        assert!(
            request
                .line
                .starts_with(&format!("POST /api/v1/datasets/{name}/sparql "))
        );
    }
}

#[test]
fn embedded_profiles_expand_before_catalog_lookup_and_keep_branches() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    let server = HttpProbe::new(None);
    let invoke = |args: &[&str]| run(p, Some(&server.url), args);
    std::fs::write(p.join("team.yml"),"version: 1\ninstances:\n  desk: {kind: embedded, environment: local, dataDir: catalog, dataset: books}\n").unwrap();
    let root = ["--config=team.yml", "--profile=desk"];
    for args in [
        &["dataset", "create", "--dataset", "books"][..],
        &["branch", "create", "review"],
    ] {
        expect(&invoke(&[&root[..], args].concat()), 0);
    }
    expect(
        &invoke(&[
            "update",
            "--profile",
            "desk",
            "--config",
            "team.yml",
            "--branch=review",
            "INSERT DATA { <urn:a> <urn:p> 1 }",
        ]),
        0,
    );
    let ask = |extra: &[&str]| {
        invoke(&[&root[..], &["query", "--format", "json"], extra, &[ASK]].concat())
    };
    assert_ask(&ask(&[]), false);
    assert_ask(&ask(&["--dataset", "books@review"]), true);
    assert!(
        expect(&ask(&["--dataset=books@review", "--branch=main"]), 2)
            .contains("different branches")
    );
    #[cfg(feature = "reasoning")]
    assert_ask(
        &ask(&["--profile", "owl-rl", "--reasoning", "demand"]),
        false,
    );
    assert!(server.finish().is_empty());
}

#[cfg(feature = "auth")]
#[test]
fn named_remote_profiles_keep_deployment_prefixes_and_dataset_precedence() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    let server = HttpProbe::new(Some(("200 OK", r#"{"boolean":false}"#)));
    let ambient = HttpProbe::new(Some(("200 OK", r#"{"boolean":false}"#)));
    std::fs::write(p.join("root.json"),serde_json::json!({"version":1,"defaultInstance":"qa",
        "instances":{"qa":{"kind":"remote","url":format!("{}/graphs/",server.url),"dataset":"books","environment":"staging"}}}).to_string()).unwrap();
    let invoke = |flags: &[&str], server: Option<&str>, dataset: Option<&str>| {
        let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_sparkles"));
        cmd.current_dir(p)
            .env("SPARKLES_CONFIG", "root.json")
            .env("XDG_CONFIG_HOME", p.join("cfg"))
            .env_remove("SPARKLES_TOKEN")
            .env_remove("SPARKLES_SERVER")
            .env_remove("SPARKLES_DATASET")
            .env("RUST_LOG", "off")
            .env("NO_PROXY", "*");
        if let Some(s) = server {
            cmd.env("SPARKLES_SERVER", s);
        }
        if let Some(d) = dataset {
            cmd.env("SPARKLES_DATASET", d);
        }
        assert_ask(
            &cmd.args(flags)
                .args(["--format", "json", ASK])
                .output()
                .unwrap(),
            false,
        );
    };
    invoke(&["--profile", "qa", "query"], Some(&ambient.url), None);
    invoke(&["query", "--server=@qa"], None, Some("ambient"));
    invoke(
        &["query", "--dataset", "chosen@review"],
        None,
        Some("ignored"),
    );
    invoke(&["query", "--dataset", "other"], Some(&ambient.url), None);
    invoke(&["query"], None, None);
    assert_eq!(ambient.finish().len(), 1);
    let requests = server.finish();
    assert_eq!(requests.len(), 3);
    for (request, suffix) in requests.iter().zip([
        "books/sparql",
        "ambient/sparql",
        "chosen/sparql?branch=review",
    ]) {
        assert_eq!(
            request.line,
            format!("POST /graphs/api/v1/datasets/{suffix} HTTP/1.1\r\n")
        );
    }
}

#[cfg(not(feature = "auth"))]
#[test]
fn named_remote_refuses_before_reading_query_in_stripped_builds() {
    let dir = tempfile::tempdir().unwrap();
    let server = HttpProbe::new(None);
    std::fs::write(
        dir.path().join("root.yml"),
        format!(
            "version: 1\ninstances:\n  qa: {{kind: remote, environment: prod, url: '{}'}}\n",
            server.url
        ),
    )
    .unwrap();
    let o = run(
        dir.path(),
        None,
        &[
            "query",
            "--server",
            "@qa",
            "--config",
            "root.yml",
            "--file",
            "missing.rq",
        ],
    );
    assert!(expect(&o, 1).contains("built without the remote client"));
    assert!(server.finish().is_empty());
}

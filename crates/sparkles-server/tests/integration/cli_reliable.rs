use super::cli_update_support::{HttpProbe, expect, run};
use std::fs;
use std::io::Write;
use std::process::{Command, Output, Stdio};

const INSERT: &str = "INSERT DATA { <urn:a> <urn:p> 1 }";

#[test]
fn preflight_rejects_competing_targets_and_inputs_before_io() {
    let dir = tempfile::tempdir().unwrap();
    let server = HttpProbe::new(None);
    for args in [
        &[
            "load",
            "--store",
            "db",
            "--server",
            &server.url,
            "missing.ttl",
        ][..],
        &["dump", "--store", "db", "--insecure-http"],
        &["patch", "--store", "db", "--dataset", "d", "missing.patch"],
        &["vector", "list", "--store", "db", "--server", &server.url],
        &[
            "index",
            "vector",
            "list",
            "--store",
            "db",
            "--server",
            &server.url,
        ],
        &["update", "--store", "db", "--file", "-", INSERT],
        &[
            "vector",
            "create",
            "--store",
            "db",
            "--name",
            "v",
            "--predicate",
            "urn:p",
            "--no-hnsw",
            "--m",
            "4",
        ],
        &[
            "graph",
            "stored",
            "put",
            "--store",
            "db",
            "q",
            "--query",
            "-",
            "--definition",
            "-",
        ],
        &[
            "graph", "validate", "shacl", "--store", "db", "--input", "-", "--shapes", "-",
        ],
        &["query", "--store", "db", "--file", "-", "ASK {}"],
        &[
            "graph", "view", "--store", "db", "explain", "--file", "-", "ASK {}",
        ],
        #[cfg(feature = "memory")]
        &[
            "ai",
            "memory",
            "--store",
            "db",
            "--server",
            &server.url,
            "status",
        ],
        #[cfg(feature = "memory")]
        &[
            "ai", "memory", "--store", "db", "query", "why", "--sparql", "-",
        ],
        #[cfg(feature = "memory")]
        &[
            "ai", "memory", "--store", "db", "assert", "--file", "-", "--fact", "s p o",
        ],
        #[cfg(feature = "memory")]
        &[
            "ai",
            "graphrag",
            "--store",
            "db",
            "--server",
            &server.url,
            "reports",
        ],
    ] {
        let o = run(dir.path(), None, args);
        assert_eq!(o.status.code(), Some(2), "{args:?}: {o:?}");
    }
    assert!(!dir.path().join("db").exists());
    #[cfg(feature = "memory")]
    {
        fs::create_dir(dir.path().join("empty")).unwrap();
        for command in ["memory", "graphrag"] {
            expect(
                &run(
                    dir.path(),
                    Some(&server.url),
                    &["ai", command, "status", "--store", "empty"],
                ),
                2,
            );
            assert_eq!(fs::read_dir(dir.path().join("empty")).unwrap().count(), 0);
        }
    }
    assert!(server.finish().is_empty());
}

#[test]
fn explicit_main_conflicts_with_a_qualified_dataset_before_io() {
    let dir = tempfile::tempdir().unwrap();
    let server = HttpProbe::new(None);
    for (cmd, input) in [
        ("load", &["missing.ttl"][..]),
        ("patch", &["missing.rdfp"]),
        ("dump", &[]),
        ("query", &["ASK {}"]),
    ] {
        let args = [
            &[cmd, "--dataset", "ds@review", "--branch", "main"][..],
            input,
        ]
        .concat();
        let out = run(dir.path(), Some(&server.url), &args);
        assert!(expect(&out, 2).contains("--dataset and --branch"));
    }
    assert!(server.finish().is_empty());
}

#[test]
fn local_writes_and_validation_need_explicit_creation() {
    let d = tempfile::tempdir().unwrap();
    fs::write(d.path().join("a.ttl"), "<urn:a> <urn:p> 1 .").unwrap();
    fs::write(
        d.path().join("a.rdfp"),
        "TX .\nA <urn:a> <urn:p> <urn:b> .\nTC .\n",
    )
    .unwrap();
    for args in [
        &["load", "--store", "missing", "a.ttl"][..],
        &["update", "--store", "missing", INSERT],
        &["patch", "--store", "missing", "a.rdfp"],
        &["config", "show", "validation", "--store", "missing"],
        &["config", "show", "validation", "--store", "missing"],
        &[
            "update", "--store", "missing", "--create", "--branch", "review", INSERT,
        ],
    ] {
        expect(&run(d.path(), None, args), 1);
        assert!(!d.path().join("missing").exists(), "{args:?}");
    }
    for args in [
        &[
            "update",
            "--create",
            "--store",
            "missing",
            "--dry-run",
            INSERT,
        ][..],
        &["load", "--create", "--dataset", "ds", "a.ttl"],
        &["patch", "--create", "--dataset", "ds", "a.rdfp"],
    ] {
        expect(&run(d.path(), Some("http://127.0.0.1:1"), args), 2);
        assert!(!d.path().join("missing").exists());
    }
}

#[test]
fn reads_and_index_creation_never_create_a_missing_database() {
    let d = tempfile::tempdir().unwrap();
    for args in [
        &["query", "--store", "db", "ASK {}"][..],
        &["dump", "--store", "db"],
        &["dataset", "stats", "--store", "db"],
        &["branch", "list", "--store", "db"],
        &["log", "--changes", "--store", "db"],
        &[
            "index",
            "vector",
            "create",
            "--store",
            "db",
            "--name",
            "v",
            "--dim",
            "3",
            "--predicate",
            "urn:p",
        ],
    ] {
        expect(&run(d.path(), Some("invalid://ambient"), args), 1);
        assert!(!d.path().join("db").exists());
    }
}

#[test]
fn load_preflights_every_path_even_with_an_explicit_codec() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("first.nt"), "<urn:s> <urn:p> <urn:o> .").unwrap();
    fs::create_dir(dir.path().join("second.nt")).unwrap();
    let out = run(
        dir.path(),
        None,
        &[
            "load",
            "--store",
            "db",
            "--create",
            "--compression",
            "none",
            "first.nt",
            "second.nt",
        ],
    );
    assert!(expect(&out, 1).contains("second.nt"));
    assert!(!dir.path().join("db").exists());
}

#[cfg(unix)]
#[test]
fn load_refuses_table_pipes_before_conversion_including_csvw_urls() {
    use std::time::Duration;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    fs::write(path.join("first.csv"), "id\n1\n").unwrap();
    assert!(
        Command::new("mkfifo")
            .current_dir(path)
            .args(["second.csv", "second.tsv"])
            .status()
            .unwrap()
            .success()
    );
    fs::write(path.join("mapping.json"), r#"{"@context":"http://www.w3.org/ns/csvw","url":"second.csv","tableSchema":{"aboutUrl":"urn:{id}"}}"#).unwrap();
    for args in [
        ["first.csv", "second.csv"],
        ["first.csv", "second.tsv"],
        ["--mapping", "mapping.json"],
    ] {
        let log = path.join("load.log");
        let child = crate::common::ServerProcess::spawn(
            Command::new(env!("CARGO_BIN_EXE_sparkles"))
                .current_dir(path)
                .args(["load", "--store", "db", "--create"])
                .args(args),
            fs::File::create(&log).unwrap(),
        );
        let status = child.wait_for_exit(Duration::from_secs(5), &log);
        let error = fs::read_to_string(&log).unwrap();
        assert_eq!(status.code(), Some(1), "{error}");
        assert!(
            error.contains("second.") && error.contains("expected a regular file"),
            "{error}"
        );
        assert!(!path.join("db").exists());
    }
}

#[test]
fn stdin_and_atomic_batch_use_the_local_target() {
    let d = tempfile::tempdir().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_sparkles"))
        .current_dir(d.path())
        .env("SPARKLES_SERVER", "invalid://ambient")
        .args(["update", "--create", "--store", "db", "--file", "-"])
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(INSERT.as_bytes())
        .unwrap();
    assert!(expect(&child.wait_with_output().unwrap(), 0).contains("db @ main"));
    let local = |args: &[&str]| run(d.path(), Some("invalid://ambient"), args);
    for invalid in [
        "# empty",
        "CLEAR ALL; CLEAR ALL",
        "ADD DEFAULT TO DEFAULT; CLEAR ALL",
        "BASE <urn:x> CLEAR ALL",
        "LOAD <file:///no/such/file>",
    ] {
        expect(
            &local(&[
                "update",
                "--store",
                "db",
                "--statement",
                "INSERT DATA { <urn:b> <urn:p> 2 }",
                "--statement",
                invalid,
            ]),
            1,
        );
        let o = local(&[
            "query",
            "--store",
            "db",
            "--format",
            "json",
            "ASK { <urn:b> ?p ?o }",
        ]);
        expect(&o, 0);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&o.stdout).unwrap()["boolean"],
            false
        );
    }
    let o = local(&[
        "update",
        "--store",
        "db",
        "--statement",
        "PREFIX e: <urn:> INSERT DATA { e:b e:p \";\" } # comment",
        "--statement",
        "INSERT DATA { <urn:c> <urn:p> 3 }",
    ]);
    assert!(expect(&o, 0).contains("commit 2"));
}

#[test]
fn dump_is_staged_until_compressor_finish_and_refuses_implicit_graph_loss() {
    let d = tempfile::tempdir().unwrap();
    let file = d.path().join("out.ttl.gz");
    let repo = d.path().join("repository");
    fs::create_dir(&repo).unwrap();
    fs::write(repo.join(sparkles::formats::BACKUP_REPOSITORY_MARKER), "{}").unwrap();
    fs::write(&file, "old").unwrap();
    fs::write(d.path().join("a.ttl"), "<urn:a> <urn:p> 1 .").unwrap();
    let local = |args: &[&str]| run(d.path(), Some("invalid://ambient"), args);
    expect(&local(&["load", "--create", "--store", "db", "a.ttl"]), 0);
    let backup = local(&["dump", "--store", "db", "--output-dir", "repository"]);
    assert!(expect(&backup, 1).contains("backup repository"));
    assert_eq!(fs::read_dir(&repo).unwrap().count(), 1);
    for flags in [
        &[][..],
        &["--graph", "default", "--max-bytes", "1"],
        &["--graph", "default", "--compress", "bad"],
    ] {
        let o = local(
            &[
                &["dump", "--store", "db", "--output", "out.ttl.gz"][..],
                flags,
            ]
            .concat(),
        );
        expect(&o, 1);
        assert_eq!(fs::read(&file).unwrap(), b"old");
        assert!(!fs::read_dir(d.path()).unwrap().flatten().any(|f| {
            f.file_name()
                .to_string_lossy()
                .starts_with(".sparkles-out-")
        }));
    }
    expect(
        &local(&[
            "dump",
            "--store",
            "db",
            "--output",
            "out.ttl.gz",
            "--format",
            "nt",
            "--graph",
            "default",
        ]),
        0,
    );
    let reader = flate2::read::GzDecoder::new(fs::File::open(file).unwrap());
    let quads = oxrdfio::RdfParser::from_format(oxrdfio::RdfFormat::NTriples)
        .for_reader(reader)
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(quads.len(), 1);
}

#[cfg(feature = "auth")]
mod remote {
    use super::*;

    const DISCOVERY: &str = r#"{"paths":{"/api/v1/datasets/{ds}/upload":{"post":{"requestBody":{"content":{"multipart/form-data":{}}}}},"/api/v1/datasets/{ds}/update":{"post":{"requestBody":{"content":{"application/vnd.sparkles.update-preview+json":{}}}}}}}"#;
    const RECEIPT: &str = r#"{"dataset":"ds","branch":"review","datasetId":"12345678-1234-1234-1234-123456789012","committed":true,"commit":{"seq":7,"parent":6,"ref":"commit:7","kind":"upload","generation":"gen-1","bulk":false}}"#;

    #[test]
    fn live_preview_preserves_the_head_and_upload_commits_both_documents() {
        let d = tempfile::tempdir().unwrap();
        let (_child, port) = crate::common::ServerProcess::start(
            crate::common::serve()
                .args(["--mem", "ds"])
                .arg("--data-dir")
                .arg(d.path().join("data")),
            &d.path().join("server.log"),
        );
        crate::common::wait_ready(port);
        let base = format!("http://127.0.0.1:{port}");
        let call = |args: &[&str]| run(d.path(), Some(&base), args);
        let preview = || {
            let o = call(&[
                "update",
                "--dataset",
                "ds",
                "--dry-run",
                "--format",
                "json",
                "--changes",
                "1",
                INSERT,
            ]);
            expect(&o, 0);
            serde_json::from_slice::<serde_json::Value>(&o.stdout).unwrap()
        };
        let first = preview();
        assert_eq!(first["branch"], "main");
        assert_eq!(first["graphs"][0]["inserted"], 1);
        assert_eq!(first["changes"]["total"], 1);
        assert_eq!(first["head"], preview()["head"]);
        let file = "_:same <urn:p> <urn:o> .\n";
        fs::write(d.path().join("a.nt"), file).unwrap();
        fs::write(d.path().join("b.nt"), "invalid").unwrap();
        let upload = || {
            call(&[
                "load",
                "--dataset",
                "ds",
                "--graph",
                "urn:g",
                "a.nt",
                "b.nt",
            ])
        };
        expect(&upload(), 1);
        assert_eq!(first["head"], preview()["head"]);
        fs::write(d.path().join("b.nt"), file).unwrap();
        let loaded = upload();
        assert!(expect(&loaded, 0).contains("loaded 2 quads from 2 input quads"));
        assert!(loaded.stdout.is_empty());
        let dump = call(&["dump", "--dataset", "ds"]);
        expect(&dump, 0);
        let data = String::from_utf8(dump.stdout).unwrap();
        let rows: Vec<_> = data.lines().collect();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|row| row.ends_with("<urn:g> .")), "{data}");
        assert_ne!(
            rows[0].split_whitespace().next(),
            rows[1].split_whitespace().next()
        );
        assert_eq!(preview()["head"], first["head"].as_u64().unwrap() + 1);

        for name in ["a.ttl", "b.ttl"] {
            fs::write(d.path().join(name), "<> <urn:p> <#obj> .").unwrap();
        }
        for _ in 0..2 {
            expect(&call(&["load", "--dataset", "ds", "a.ttl", "b.ttl"]), 0);
            let dump = call(&["dump", "--dataset", "ds"]);
            expect(&dump, 0);
            let data = String::from_utf8(dump.stdout).unwrap();
            assert_eq!(data.lines().count(), 4, "{data}");
            for name in ["a.ttl", "b.ttl"] {
                assert!(
                    data.contains(&format!("<file:///{name}> <urn:p> <file:///{name}#obj>")),
                    "{data}"
                );
            }
        }
    }

    #[test]
    fn duplicate_multipart_bases_fail_before_post() {
        let d = tempfile::tempdir().unwrap();
        for dir in ["a", "b"] {
            let path = d.path().join(dir);
            fs::create_dir(&path).unwrap();
            fs::write(path.join("data.ttl"), "<> <urn:p> <#obj> .").unwrap();
        }
        let probe = HttpProbe::new(Some(("200 OK", DISCOVERY)));
        let out = run(
            d.path(),
            Some(&probe.url),
            &["load", "--dataset", "ds", "a/data.ttl", "b/data.ttl"],
        );
        assert!(expect(&out, 1).contains("duplicate multipart document base"));
        let requests = probe.finish();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].line.starts_with("GET "));
    }

    #[test]
    fn multipart_is_one_request_and_legacy_failures_never_replay() {
        let d = tempfile::tempdir().unwrap();
        let load = |server: &HttpProbe| {
            run(
                d.path(),
                Some(&server.url),
                &[
                    "load",
                    "--dataset",
                    "ds",
                    "--branch",
                    "review",
                    "--graph",
                    "urn:g",
                    "a.ttl",
                    "b.nt",
                    "c.ttl",
                ],
            )
        };
        fs::write(d.path().join("a.ttl"), "_:x <urn:p> 1 .").unwrap();
        let probe = HttpProbe::new(None);
        expect(&load(&probe), 1);
        assert!(probe.finish().is_empty());
        fs::write(d.path().join("b.nt"), "_:x <urn:p> <urn:b> .").unwrap();
        fs::write(d.path().join("c.ttl"), "_:x <urn:p> 3 .").unwrap();
        let probe = HttpProbe::responses(
            |i| Some(("200 OK", if i == 0 { DISCOVERY } else { RECEIPT })),
            "application/json",
        );
        let out = load(&probe);
        let progress = expect(&out, 0);
        assert!(progress.contains("commit 12345678-1234-1234-1234-123456789012:7"));
        assert!(!progress.contains(" quads"), "{progress}");
        assert!(out.stdout.is_empty());
        let requests = probe.finish();
        assert_eq!(requests.len(), 2);
        assert!(
            requests[1]
                .line
                .contains("/api/v1/datasets/ds/upload?branch=review&receipt=true&graph=urn%3Ag")
        );
        assert_eq!(
            String::from_utf8_lossy(&requests[1].body)
                .matches("filename=")
                .count(),
            3
        );
        let multipart = String::from_utf8_lossy(&requests[1].body).to_ascii_lowercase();
        for filename in ["a.ttl", "b.nt", "c.ttl"] {
            assert!(
                multipart.contains(&format!("filename=\"{filename}\"")),
                "{multipart}"
            );
            assert!(
                multipart.contains(&format!("content-location: file:///{filename}")),
                "{multipart}"
            );
        }
        for malformed in [
            "invalid",
            r#"{"datasetId":"12345678-1234-1234-1234-123456789012","committed":true,"commit":{"seq":7,"ref":"commit:8"}}"#,
            r#"{"datasetId":"12345678-1234-1234-1234-123456789012","committed":false,"commit":{"seq":7},"dryRun":true}"#,
        ] {
            let probe = HttpProbe::responses(
                move |i| Some(("200 OK", if i == 0 { DISCOVERY } else { malformed })),
                "application/json",
            );
            let out = load(&probe);
            let msg = expect(&out, 1);
            assert!(
                msg.contains(
                    r#"receipt unknown for ["a.ttl", "b.nt", "c.ttl"] · completed [] · pending []"#
                ),
                "{msg}"
            );
            assert!(out.stdout.is_empty());
            assert_eq!(probe.finish().len(), 2);
        }
        fs::write(d.path().join("b.nt"), "invalid").unwrap();
        let probe = HttpProbe::new(Some(("404 Not Found", "{}")));
        assert!(expect(&load(&probe), 1).contains("b.nt"));
        assert_eq!(probe.finish().len(), 1);
        fs::write(d.path().join("b.nt"), "_:x <urn:p> <urn:b> .").unwrap();
        for (status, body, marker) in [
            ("422 Unprocessable Entity", "{}", "failed"),
            ("200 OK", "{}", "receipt unknown"),
            ("200 OK", "oops", "receipt unknown"),
            ("200 OK", RECEIPT, "receipt unknown"),
            (
                "200 OK",
                r#"{"dataset":"ds","branch":"review","datasetId":"12345678-1234-1234-1234-123456789012","committed":false,"commit":{"seq":6,"parent":5,"ref":"commit:6","kind":"upload","generation":"gen-1","bulk":false}}"#,
                "receipt unknown",
            ),
            (
                "200 OK",
                r#"{"dataset":"ds","branch":"review","datasetId":"aaaaaaaa-1234-1234-1234-123456789012","committed":true,"commit":{"seq":8,"parent":7,"ref":"commit:8","kind":"upload","generation":"gen-1","bulk":false}}"#,
                "receipt unknown",
            ),
        ] {
            let probe = HttpProbe::responses(
                move |i| {
                    Some(match i {
                        0 => ("404 Not Found", "{}"),
                        1 => ("200 OK", RECEIPT),
                        _ => (status, body),
                    })
                },
                "application/json",
            );
            let out = load(&probe);
            let msg = expect(&out, 1);
            for part in [
                marker,
                "completed [\"a.ttl\"]",
                "pending",
                "b.nt",
                "c.ttl",
                ":7",
            ] {
                assert!(msg.contains(part), "{msg}");
            }
            assert!(out.stdout.is_empty());
            if marker == "failed" {
                assert!(msg.contains(r#"pending ["b.nt", "c.ttl"]"#), "{msg}");
            } else {
                assert!(msg.contains(r#"receipt unknown for ["b.nt"]"#), "{msg}");
                assert!(msg.contains(r#"pending ["c.ttl"]"#), "{msg}");
            }
            let requests = probe.finish();
            assert_eq!(requests.len(), 3);
            assert!(requests[1..].iter().all(|r| {
                r.line
                    .contains("/ds%40review/data?receipt=true&graph=urn%3Ag")
            }));
        }
    }

    #[test]
    fn legacy_load_checks_branch_ids_before_sending_the_next_file() {
        const REVIEW: &str = "200 OK\r\nSparkles-Branch-Id: aaaaaaaa-1234-1234-1234-123456789012";
        const REPLACED: &str = "200 OK\r\nSparkles-Branch-Id: bbbbbbbb-1234-1234-1234-123456789012";
        const UNCHANGED: &str = r#"{"dataset":"ds","branch":"review","datasetId":"12345678-1234-1234-1234-123456789012","committed":false,"commit":{"seq":7,"parent":6,"ref":"commit:7","kind":"upload","generation":"gen-1","bulk":false}}"#;
        const LATER: &str = r#"{"dataset":"ds","branch":"review","datasetId":"12345678-1234-1234-1234-123456789012","committed":true,"commit":{"seq":10,"parent":9,"ref":"commit:10","kind":"upload","generation":"gen-1","bulk":false}}"#;
        let dir = tempfile::tempdir().unwrap();
        for name in ["a.nt", "b.nt", "c.nt"] {
            fs::write(dir.path().join(name), "<urn:s> <urn:p> <urn:o> .").unwrap();
        }
        for replaced in [true, false] {
            let probe = HttpProbe::responses(
                move |i| {
                    Some(match i {
                        0 => ("404 Not Found", "{}"),
                        1 => (REVIEW, RECEIPT),
                        2 if replaced => (REPLACED, LATER),
                        2 => (REVIEW, UNCHANGED),
                        _ => (REVIEW, LATER),
                    })
                },
                "application/json",
            );
            let out = run(
                dir.path(),
                Some(&probe.url),
                &["load", "--dataset", "ds@review", "a.nt", "b.nt", "c.nt"],
            );
            let msg = expect(&out, i32::from(replaced));
            assert!(out.stdout.is_empty());
            if replaced {
                assert!(msg.contains(r#"receipt unknown for ["b.nt"]"#), "{msg}");
                assert!(msg.contains(r#"pending ["c.nt"]"#), "{msg}");
                assert_eq!(probe.finish().len(), 3);
            } else {
                assert!(
                    msg.contains("unchanged head") && msg.contains(":10"),
                    "{msg}"
                );
                assert_eq!(probe.finish().len(), 4);
            }
        }
    }

    #[test]
    fn missing_historical_snapshot_never_publishes_an_empty_graph() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("kept.nq");
        fs::write(&path, b"original").unwrap();
        let probe = HttpProbe::responses(
            |i| {
                Some(if i == 0 {
                    ("200 OK", "{}")
                } else {
                    ("404 Not Found", "")
                })
            },
            "application/json",
        );
        let output = run(
            d.path(),
            Some(&probe.url),
            &[
                "dump",
                "--dataset",
                "ds",
                "--at",
                "snapshot:missing",
                "--graph",
                "default",
                "--output",
                "kept.nq",
            ],
        );
        assert!(expect(&output, 1).contains("404"));
        let requests = probe.finish();
        assert_eq!(requests.len(), 2);
        assert!(
            requests[1]
                .line
                .starts_with("HEAD /api/v1/datasets/ds/data?at=snapshot%3Amissing")
        );
        assert_eq!(fs::read(path).unwrap(), b"original");
    }

    #[test]
    fn truncated_transfers_preserve_files_and_report_partial_stdout() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("kept.nq");
        fs::write(&path, b"original").unwrap();
        static BODY: std::sync::LazyLock<String> =
            std::sync::LazyLock::new(|| "<urn:s> <urn:p> <urn:o> .\n".repeat(4096));
        for file in [true, false] {
            let probe = HttpProbe::truncated(&BODY, "application/n-quads");
            let mut args = vec!["dump", "--dataset", "ds"];
            if file {
                args.extend(["--output", "kept.nq"]);
            }
            let output = run(d.path(), Some(&probe.url), &args);
            let err = expect(&output, 1);
            if file {
                assert!(output.stdout.is_empty());
                assert_eq!(fs::read(&path).unwrap(), b"original");
            } else {
                assert!(!output.stdout.is_empty());
                assert!(err.contains("partial output"), "{err}");
            }
            assert_eq!(probe.finish().len(), 1);
        }
        let probe =
            HttpProbe::with_content_type(Some(("200 OK", "binary")), "application/rdf+thrift");
        let output = run(
            d.path(),
            Some(&probe.url),
            &["query", "--dataset", "ds", "--format", "json", "ASK {}"],
        );
        assert!(expect(&output, 1).contains("unexpected result media type"));
        assert!(output.stdout.is_empty());
        assert_eq!(probe.finish().len(), 1);
    }

    /// Advertises previews on all three bulk routes, inline and by reference.
    const BULK_DISCOVERY: &str = r##"{"paths":{"/api/v1/datasets/{ds}/upload":{"post":{"parameters":[{"name":"dryRun","in":"query"}],"requestBody":{"content":{"multipart/form-data":{}}}}},"/{ds}/data":{"post":{"parameters":[{"name":"dryRun","in":"query"}]}},"/api/v1/datasets/{ds}/patch":{"post":{"parameters":[{"$ref":"#/components/parameters/dryRun"}]}}},"components":{"parameters":{"dryRun":{"name":"dryRun","in":"query"}}}}"##;

    #[test]
    fn live_bulk_previews_match_the_writes_and_change_nothing() {
        let d = tempfile::tempdir().unwrap();
        let (_child, port) = crate::common::ServerProcess::start(
            crate::common::serve()
                .args(["--mem", "ds"])
                .arg("--data-dir")
                .arg(d.path().join("data")),
            &d.path().join("server.log"),
        );
        crate::common::wait_ready(port);
        let base = format!("http://127.0.0.1:{port}");
        for (name, text) in [
            (
                "a.nt",
                "<urn:a> <urn:p> \"1\"^^<http://www.w3.org/2001/XMLSchema#integer> .\n",
            ),
            (
                "b.nt",
                "<urn:b> <urn:p> \"2\"^^<http://www.w3.org/2001/XMLSchema#integer> .\n",
            ),
            (
                "c.rdfp",
                "A <urn:c> <urn:p> \"3\"^^<http://www.w3.org/2001/XMLSchema#integer> .\nD <urn:a> <urn:p> \"1\"^^<http://www.w3.org/2001/XMLSchema#integer> .\n",
            ),
        ] {
            fs::write(d.path().join(name), text).unwrap();
        }
        for (args, inserted, deleted) in [
            (&["load", "a.nt", "b.nt"][..], 2, 0),
            (&["load", "--graph", "urn:g", "a.nt"], 1, 0),
            (&["patch", "c.rdfp"], 1, 1),
        ] {
            let command = [args, &["--dataset", "ds"]].concat();
            let preview = || {
                let o = run(
                    d.path(),
                    Some(&base),
                    &[&command[..], &["--dry-run"]].concat(),
                );
                expect(&o, 0);
                serde_json::from_slice::<serde_json::Value>(&o.stdout).unwrap()
            };
            let first = preview();
            assert_eq!(first["version"], 1);
            assert_eq!(first["dryRun"], true);
            assert_eq!(first["outcome"], "commit");
            assert_eq!(first["commit"]["inserted"], inserted, "{args:?}");
            assert_eq!(first["commit"]["deleted"], deleted, "{args:?}");
            // the preview left the head where it was
            assert_eq!(preview()["head"], first["head"]);
            expect(&run(d.path(), Some(&base), &command), 0);
            let after = preview();
            assert_eq!(after["head"], first["commit"]["seq"], "{args:?}");
            assert_eq!(after["outcome"], "no-change", "{args:?}");
        }
        let mut child = Command::new(env!("CARGO_BIN_EXE_sparkles"))
            .current_dir(d.path())
            .env("XDG_CONFIG_HOME", d.path().join("config"))
            .args(["load", "--server", &base, "--dataset", "ds", "--dry-run"])
            .args(["--input-format", "nt", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"<urn:stdin> <urn:p> \"1\"^^<http://www.w3.org/2001/XMLSchema#integer> .\n")
            .unwrap();
        let o = child.wait_with_output().unwrap();
        expect(&o, 0);
        let doc: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
        assert_eq!(doc["commit"]["inserted"], 1);
    }

    #[test]
    fn bulk_previews_send_no_write_to_a_server_without_them() {
        let d = tempfile::tempdir().unwrap();
        fs::write(
            d.path().join("a.nt"),
            "<urn:a> <urn:p> \"1\"^^<http://www.w3.org/2001/XMLSchema#integer> .\n",
        )
        .unwrap();
        fs::write(
            d.path().join("b.nt"),
            "<urn:b> <urn:p> \"1\"^^<http://www.w3.org/2001/XMLSchema#integer> .\n",
        )
        .unwrap();
        fs::write(
            d.path().join("c.rdfp"),
            "A <urn:c> <urn:p> \"1\"^^<http://www.w3.org/2001/XMLSchema#integer> .\n",
        )
        .unwrap();
        for (discovery, args, message) in [
            (DISCOVERY, &["load", "a.nt"][..], "does not advertise"),
            (DISCOVERY, &["load", "a.nt", "b.nt"], "does not advertise"),
            (DISCOVERY, &["patch", "c.rdfp"], "does not advertise"),
            // files that need separate commits have no single preview
            (
                r#"{"paths":{}}"#,
                &["load", "a.nt", "b.nt"],
                "Preview one file at a time",
            ),
        ] {
            let probe = HttpProbe::new(Some(("200 OK", discovery)));
            let o = run(
                d.path(),
                Some(&probe.url),
                &[args, &["--dataset", "ds", "--dry-run"]].concat(),
            );
            assert!(expect(&o, 1).contains(message), "{args:?}: {o:?}");
            assert!(o.stdout.is_empty());
            let requests = probe.finish();
            assert!(!requests.is_empty());
            assert!(
                requests
                    .iter()
                    .all(|r| r.line.starts_with("GET /api/v1/openapi.json ")),
                "{requests:?}"
            );
        }
    }

    #[test]
    fn bulk_preview_refusals_are_reported_and_unmarked_answers_are_not() {
        const HEAD: &str = r#""dryRun":true,"committed":false,"wouldCommit":false,"dataset":"ds","datasetId":"12345678-1234-1234-1234-123456789012","branch":"main","head":2,"commit":{"seq":2},"graphs":[]"#;
        let rejected: &'static str =
            format!(r#"{{{HEAD},"outcome":"rejected","error":"the write does not conform"}}"#)
                .leak();
        // a report of many validation results is larger than an error's diagnostic
        let large: &'static str = format!(
            r#"{{{HEAD},"outcome":"rejected","error":"the write does not conform","validation":{{"results":["{}"]}}}}"#,
            "x".repeat(200 << 10)
        )
        .leak();
        let d = tempfile::tempdir().unwrap();
        fs::write(
            d.path().join("a.nt"),
            "<urn:a> <urn:p> \"1\"^^<http://www.w3.org/2001/XMLSchema#integer> .\n",
        )
        .unwrap();
        fs::write(
            d.path().join("c.rdfp"),
            "A <urn:c> <urn:p> \"1\"^^<http://www.w3.org/2001/XMLSchema#integer> .\n",
        )
        .unwrap();
        for args in [&["load", "a.nt"][..], &["patch", "c.rdfp"]] {
            for (status, body, message, report) in [
                (
                    "422 Unprocessable Content\r\nSparkles-Dry-Run: true\r\nSparkles-Dry-Run-Outcome: rejected",
                    rejected,
                    "preview outcome: rejected",
                    true,
                ),
                (
                    "422 Unprocessable Content\r\nSparkles-Dry-Run: true\r\nSparkles-Dry-Run-Outcome: rejected",
                    large,
                    "preview outcome: rejected",
                    true,
                ),
                // the headers and the report disagree
                (
                    "422 Unprocessable Content\r\nSparkles-Dry-Run: true\r\nSparkles-Dry-Run-Outcome: storage-refused",
                    rejected,
                    "invalid preview summary",
                    false,
                ),
                // the status and the outcome disagree
                (
                    "412 Precondition Failed\r\nSparkles-Dry-Run: true",
                    rejected,
                    "invalid preview summary",
                    false,
                ),
                // the server took the write for an ordinary one
                ("200 OK", RECEIPT, "receipt unknown", false),
            ] {
                let probe = HttpProbe::responses(
                    move |i| {
                        Some(if i == 0 {
                            ("200 OK", BULK_DISCOVERY)
                        } else {
                            (status, body)
                        })
                    },
                    "application/json",
                );
                let o = run(
                    d.path(),
                    Some(&probe.url),
                    &[args, &["--dataset", "ds", "--dry-run"]].concat(),
                );
                assert!(expect(&o, 1).contains(message), "{args:?}: {o:?}");
                assert_eq!(!o.stdout.is_empty(), report, "{o:?}");
                if report {
                    let doc: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
                    assert_eq!(doc["outcome"], "rejected");
                    assert_eq!(doc["version"], 1);
                    assert_eq!(o.stdout.len() > 200 << 10, body == large);
                }
                let requests = probe.finish();
                assert_eq!(requests.len(), 2, "{requests:?}");
                assert!(requests[1].line.contains("dryRun=true"), "{requests:?}");
            }
        }
    }

    #[test]
    fn preview_needs_an_advertisement_and_a_typed_summary() {
        let d = tempfile::tempdir().unwrap();
        const TEXT: &str = r#"INSERT DATA { <urn:a> <urn:p> "&update=DROP+ALL&query=x" }"#;
        let preview = |probe: &HttpProbe| {
            run(
                d.path(),
                Some(&probe.url),
                &[
                    "update",
                    "--dataset",
                    "ds",
                    "--dry-run",
                    "--format",
                    "json",
                    TEXT,
                ],
            )
        };
        let probe = HttpProbe::new(Some(("200 OK", r#"{"paths":{}}"#)));
        expect(&preview(&probe), 1);
        let req = probe.finish();
        assert_eq!(req.len(), 1);
        assert!(req[0].line.starts_with("GET /api/v1/openapi.json "));
        let probe = HttpProbe::responses(
            |i| {
                Some(if i == 0 {
                    ("200 OK", DISCOVERY)
                } else {
                    (
                        "200 OK\r\nSparkles-Dry-Run: true\r\nSparkles-Dry-Run-Outcome: commit",
                        r#"{"dryRun":true,"committed":false,"wouldCommit":true,"head":2,"outcome":"commit","graphs":[{"graph":null,"inserted":"1","deleted":0}]}"#,
                    )
                })
            },
            "application/json",
        );
        assert!(expect(&preview(&probe), 1).contains("invalid preview summary"));
        let req = probe.finish();
        assert_eq!(req.len(), 2);
        assert!(
            req[1]
                .headers
                .iter()
                .any(|h| h == "content-type: application/vnd.sparkles.update-preview+json")
        );
        assert!(!req[1].body.contains(&b'&'));
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&req[1].body).unwrap()["previewUpdate"],
            TEXT
        );
        let probe = HttpProbe::responses(
            |i| {
                Some(if i == 0 {
                    ("200 OK", DISCOVERY)
                } else {
                    (
                        "200 OK\r\nSparkles-Dry-Run: true\r\nSparkles-Dry-Run-Outcome: no-change",
                        r#"{"dryRun":true,"committed":false,"wouldCommit":true,"head":2,"outcome":"commit","graphs":[{"graph":null,"inserted":1,"deleted":0}]}"#,
                    )
                })
            },
            "application/json",
        );
        let output = preview(&probe);
        assert!(expect(&output, 1).contains("invalid preview summary"));
        assert!(output.stdout.is_empty());
        assert_eq!(probe.finish().len(), 2);
    }
}

#[test]
fn orphan_options_and_competing_sources_fail_before_io() {
    let dir = tempfile::tempdir().unwrap();
    let server = HttpProbe::new(None);
    for args in [
        &[
            "update",
            "--dataset",
            "d",
            "--outbound-timeout",
            "60",
            "--file",
            "missing",
        ][..],
        &["patch", "--dataset", "d", "--no-validate", "missing"],
        &[
            "load",
            "--dataset",
            "d",
            "--parse-mode",
            "auto",
            "missing.ttl",
        ],
        &["load", "--store", "db", "--lookup", "missing.csv"],
        &[
            "load",
            "--store",
            "db",
            "--mapping-kind",
            "template",
            "missing.csv",
        ],
        &["graph", "schema", "--store", "db", "--input", "missing.ttl"],
        &[
            "graph",
            "schema",
            "--profiles",
            "--shapes",
            "guard",
            "--store",
            "db",
        ],
        &["graph", "schema", "--input", "missing.ttl", "--diff", "1"],
        &[
            "graph",
            "view",
            "put",
            "v",
            "--dataset",
            "d",
            "--wait",
            "600",
            "--file",
            "-",
        ],
        &[
            "vector",
            "reembed",
            "--dataset",
            "d",
            "--name",
            "v",
            "--embed-timeout",
            "3600",
        ],
        &[
            "index",
            "vector",
            "reembed",
            "--dataset",
            "d",
            "--name",
            "v",
            "--embedding-secret",
            "key=env:NAME",
        ],
        &[
            "vector",
            "create",
            "--dataset",
            "d",
            "--name",
            "v",
            "--predicate",
            "urn:p",
            "--embed-api-key-file",
            "missing",
        ],
        &[
            "vector",
            "create",
            "--store",
            "db",
            "--name",
            "v",
            "--predicate",
            "urn:p",
            "--no-hnsw",
            "--exact-threshold",
            "1",
        ],
        &["tools", "parse-query", "--file", "-", "ASK {}"],
        &["tools", "parse-update", "--file", "-", INSERT],
        &[
            "graph",
            "stored",
            "put",
            "--store",
            "db",
            "q",
            "--file",
            "-",
            "--definition",
            "missing",
        ],
        #[cfg(feature = "memory")]
        &[
            "ai",
            "memory",
            "--dataset",
            "d",
            "query",
            "--file",
            "-",
            "why",
        ],
        #[cfg(feature = "memory")]
        &[
            "ai",
            "memory",
            "--dataset",
            "d",
            "query",
            "--format",
            "json",
            "--format",
            "csv",
            "--file",
            "-",
        ],
        #[cfg(feature = "memory")]
        &[
            "ai",
            "memory",
            "--dataset",
            "d",
            "assert",
            "--graph",
            "urn:g",
            "--file",
            "-",
        ],
        #[cfg(feature = "memory")]
        &[
            "ai",
            "memory",
            "--dataset",
            "d",
            "brief",
            "--entity",
            "urn:e",
            "--project-key",
            "p",
        ],
        #[cfg(feature = "memory")]
        &[
            "ai",
            "graphrag",
            "--dataset",
            "d",
            "--model-secret",
            "key=env:NAME",
            "reports",
        ],
        #[cfg(feature = "memory")]
        &[
            "ai",
            "graphrag",
            "--dataset",
            "d",
            "--outbound-timeout",
            "60",
            "status",
        ],
    ] {
        let out = run(dir.path(), Some(&server.url), args);
        assert_eq!(out.status.code(), Some(2), "{args:?} {out:?}");
    }
    for args in [
        &["query", "--input", "-", "--file", "-"][..],
        &["load", "--create", "--store", "db", "-", "-"],
    ] {
        assert!(
            expect(&run(dir.path(), Some(&server.url), args), 1)
                .contains("stdin can only be read once")
        );
    }
    assert!(!dir.path().join("db").exists());
    assert!(server.finish().is_empty());
}

fn with_stdin(dir: &std::path::Path, args: &[&str], input: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_sparkles"))
        .current_dir(dir)
        .env("XDG_CONFIG_HOME", dir.join("config"))
        .env("SPARKLES_SERVER", "invalid://ambient")
        .env("SPARKLES_DATASET", "ignored@elsewhere")
        .env("SPARKLES_MEMORY_DATASET", "invalid/ambient")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn local_stdin_and_receipts_follow_the_chosen_database_and_branch() {
    let d = tempfile::tempdir().unwrap();
    let local = |args: &[&str], input| with_stdin(d.path(), args, input);
    let missing = local(&["update", "--store", "db", "--file", "-"], INSERT);
    expect(&missing, 1);
    assert!(!d.path().join("db").exists());
    fs::create_dir(d.path().join("db")).unwrap();
    #[cfg(feature = "mcp")]
    expect(&local(&["ai", "mcp", "--store", "db"], ""), 1);
    #[cfg(feature = "memory")]
    for command in [
        &["ai", "memory", "--store", "db", "query", "--file", "-"][..],
        &["ai", "graphrag", "--store", "db", "reports"],
    ] {
        expect(&local(command, ""), 2);
    }
    assert_eq!(fs::read_dir(d.path().join("db")).unwrap().count(), 0);
    fs::write(d.path().join("data.ttl"), "<urn:a> <urn:p> 1 .").unwrap();
    let load = local(&["load", "--store", "db", "--create", "data.ttl"], "");
    assert!(expect(&load, 0).contains("db @ main"));
    expect(
        &local(&["branch", "create", "--store", "db", "review"], ""),
        0,
    );
    let update = local(
        &[
            "update", "--store", "db", "--branch", "review", "--file", "-",
        ],
        "INSERT DATA { <urn:branch> <urn:p> 1 }",
    );
    assert!(expect(&update, 0).contains("db @ review"));
    for (branch, expected) in [("review", true), ("main", false)] {
        let query = local(
            &[
                "query", "--store", "db", "--branch", branch, "--file", "-", "--format", "json",
            ],
            "ASK { <urn:branch> <urn:p> 1 }",
        );
        expect(&query, 0);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&query.stdout).unwrap()["boolean"],
            expected
        );
    }
    let vector = local(
        &[
            "index",
            "vector",
            "create",
            "--store",
            "db",
            "--name",
            "v",
            "--dim",
            "3",
            "--predicate",
            "urn:vector",
        ],
        "",
    );
    assert!(expect(&vector, 0).contains("db @ main"));
    #[cfg(feature = "memory")]
    {
        let assertion = local(
            &[
                "ai", "memory", "--store", "db", "--format", "json", "assert", "--file", "-",
            ],
            r#"{"graph":"urn:g","allowUnknownIris":true,"facts":[{"s":"<urn:a>","p":"<urn:p>","o":"<urn:b>"}]}"#,
        );
        assert!(assertion.status.success(), "{assertion:?}");
        let receipt: serde_json::Value = serde_json::from_slice(&assertion.stdout).unwrap();
        assert_eq!(receipt["dataset"], "db");
        assert_eq!(receipt["branch"], "main");
        assert!(receipt["target"].as_str().unwrap().ends_with("/db"));
        let query = local(
            &["query", "--store", "db", "--file", "-", "--format", "json"],
            "ASK { GRAPH <urn:g> { <urn:a> <urn:p> <urn:b> } }",
        );
        expect(&query, 0);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&query.stdout).unwrap()["boolean"],
            true
        );
        let conflict = local(
            &[
                "ai", "memory", "assert", "--store", "db", "--branch", "main", "--file", "-",
            ],
            r#"{"branch":"review","graph":"urn:g"}"#,
        );
        assert!(expect(&conflict, 2).contains("--branch conflicts"));
        expect(
            &local(&["ai", "graphrag", "--store", "db", "reports"], ""),
            0,
        );
    }
}

#[test]
fn convert_and_load_reject_the_same_incompatible_mapping_options() {
    let dir = tempfile::tempdir().unwrap();
    for command in [
        &["tools", "convert", "--input-format", "csv"][..],
        &["load", "--store", "db", "--create"],
    ] {
        for (kind, option, value, message) in [
            (
                "template",
                "--template",
                "second.rq",
                "either --template or --mapping",
            ),
            ("csvw", "--source", "in=source.csv", "require an R2RML"),
            (
                "csvw",
                "--connection",
                "db=sqlite:local",
                "require an R2RML",
            ),
            ("csvw", "--max-json-mb", "4", "require an R2RML"),
        ] {
            let mut args = command.to_vec();
            args.extend([
                "--mapping",
                "first",
                "--mapping-kind",
                kind,
                option,
                value,
                "missing.csv",
            ]);
            let output = run(dir.path(), None, &args);
            assert!(expect(&output, 1).contains(message), "{args:?} {output:?}");
        }
    }
    assert!(!dir.path().join("db").exists());
}

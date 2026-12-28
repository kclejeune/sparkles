//! X12 process contracts sampled from CLI candidate 295c4455ef6f1c834fe0bc75ea4f70b6de73aa1e.
//! Exact comparisons protect machine output. Human diagnostics are checked by channel
//! and by the detail that distinguishes the outcome.

use super::BIN;
use serde_json::{Value, json};
use std::fs;
use std::io::{self, Read};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};
#[path = "scenarios/remote.rs"]
mod remote;

const DATA: &str = "<urn:a> <urn:p> \"\" .\n<urn:b> <urn:p> \"été\"@fr .\n";
const SELECT: &str = "SELECT ?s ?o ?missing WHERE { ?s <urn:p> ?o } ORDER BY ?s";
const ASK_ABSENT: &str = "ASK { <urn:absent> <urn:p> ?o }";
const FALSE_JSON: &str = "{\"head\":{},\"boolean\":false}\n";
const SELECT_JSON: &str = concat!(
    r#"{"head":{"vars":["s","o","missing"]},"results":{"bindings":["#,
    r#"{"s":{"type":"uri","value":"urn:a"},"o":{"type":"literal","value":""}},"#,
    r#"{"s":{"type":"uri","value":"urn:b"},"o":{"type":"literal","value":"été","xml:lang":"fr"}}"#,
    "]}}\n"
);
const TSV: &str = "?s\t?o\t?missing\n<urn:a>\t\"\"\t\n<urn:b>\t\"été\"@fr\t\n\n";
const XML: &str = concat!(
    r#"<?xml version="1.0"?><sparql xmlns="http://www.w3.org/2005/sparql-results#">"#,
    r#"<head><variable name="s"/><variable name="o"/><variable name="missing"/></head>"#,
    r#"<results><result><binding name="s"><uri>urn:a</uri></binding>"#,
    r#"<binding name="o"><literal></literal></binding></result><result>"#,
    r#"<binding name="s"><uri>urn:b</uri></binding>"#,
    r#"<binding name="o"><literal xml:lang="fr">été</literal></binding>"#,
    "</result></results></sparql>\n"
);
const UPDATE: &str = r#"INSERT DATA { <urn:c> <urn:p> "new" }"#;
const CAPTURE_LIMIT: u64 = 128 * 1024;
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(2);
const WAIT_STEP: Duration = Duration::from_millis(5);

struct TestChild(Child);

impl TestChild {
    fn terminate(&mut self) -> io::Result<ExitStatus> {
        if let Err(error) = self.0.kill() {
            return self.0.try_wait()?.ok_or(error);
        }
        let deadline = Instant::now() + CLEANUP_TIMEOUT;
        loop {
            if let Some(status) = self.0.try_wait()? {
                return Ok(status);
            }
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "child did not exit",
                ));
            }
            std::thread::sleep(WAIT_STEP);
        }
    }
}

impl Drop for TestChild {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.terminate();
        }
    }
}

fn drain_pipe(pipe: impl Read + Send + 'static) -> Receiver<io::Result<Vec<u8>>> {
    let (done, captured) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = pipe
            .take(CAPTURE_LIMIT + 1)
            .read_to_end(&mut bytes)
            .map(|_| bytes);
        let _ = done.send(result);
    });
    captured
}

struct Fixture(tempfile::TempDir);

impl Fixture {
    fn new() -> Self {
        let fixture = Self(tempfile::tempdir().unwrap());
        fixture.write("data.ttl", DATA);
        fixture
    }

    fn dir(&self) -> &Path {
        self.0.path()
    }

    fn write(&self, file: &str, contents: &str) {
        fs::write(self.dir().join(file), contents).unwrap();
    }

    fn run(&self, args: &[&str]) -> Output {
        let mut command = Command::new(BIN);
        command
            .args(args)
            .current_dir(self.dir())
            .env_clear()
            .env("HOME", self.dir())
            .env("USERPROFILE", self.dir())
            .env("XDG_CONFIG_HOME", self.dir())
            .env("XDG_DATA_HOME", self.dir())
            .env("TMPDIR", self.dir())
            .env("TEMP", self.dir())
            .env("NO_COLOR", "1")
            .env("RUST_LOG", "off");
        #[cfg(windows)]
        if let Some(root) = std::env::var_os("SystemRoot") {
            command.env("SystemRoot", root);
        }
        let mut child = TestChild(
            command
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap_or_else(|e| panic!("{args:?}: {e}")),
        );
        let stdout = drain_pipe(child.0.stdout.take().unwrap());
        let stderr = drain_pipe(child.0.stderr.take().unwrap());
        let deadline = Instant::now() + Duration::from_secs(30);
        let (status, timed_out) = loop {
            if let Some(status) = child
                .0
                .try_wait()
                .unwrap_or_else(|e| panic!("{args:?}: {e}"))
            {
                break (status, false);
            }
            if Instant::now() >= deadline {
                let status = child
                    .terminate()
                    .unwrap_or_else(|e| panic!("CLI timed out and cleanup failed: {args:?}: {e}"));
                break (status, true);
            }
            std::thread::sleep(WAIT_STEP);
        };
        let captured = |name, stream: Receiver<io::Result<Vec<u8>>>| {
            stream
                .recv_timeout(CLEANUP_TIMEOUT)
                .unwrap_or_else(|e| panic!("reading {name}: {args:?}: {e}"))
                .unwrap_or_else(|e| panic!("reading {name}: {args:?}: {e}"))
        };
        let output = Output {
            status,
            stdout: captured("stdout", stdout),
            stderr: captured("stderr", stderr),
        };
        assert!(
            !timed_out,
            "CLI timed out: {args:?}\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            output.stdout.len().max(output.stderr.len()) as u64 <= CAPTURE_LIMIT,
            "CLI output exceeded {CAPTURE_LIMIT} bytes: {args:?}"
        );
        output
    }

    #[track_caller]
    fn expect(&self, args: &[&str], code: i32, stdout: &str) -> Output {
        let output = self.run(args);
        assert_status(&output, code, args);
        assert_channel(&output.stdout, stdout, args);
        output
    }

    #[track_caller]
    fn payload(&self, args: &[&str], stdout: &str) {
        assert_channel(&self.expect(args, 0, stdout).stderr, "", args);
    }

    #[track_caller]
    fn failure(&self, args: &[&str], code: i32, diagnostic: &str) {
        assert_diagnostic(&self.expect(args, code, ""), diagnostic);
    }

    fn seed(&self) {
        self.expect(&["load", "--create", "--store", "db", "data.ttl"], 0, "");
    }

    fn local_ask(&self, query: &str, expected: bool) {
        self.payload(
            &["query", "--store", "db", "--format", "json", query],
            &format!("{{\"head\":{{}},\"boolean\":{expected}}}\n"),
        );
    }
}

#[track_caller]
fn assert_channel(actual: &[u8], expected: &str, args: &[&str]) {
    assert_eq!(std::str::from_utf8(actual).unwrap(), expected, "{args:?}");
}

#[track_caller]
fn assert_status(output: &Output, code: i32, args: &[&str]) {
    assert_eq!(
        output.status.code(),
        Some(code),
        "{args:?}\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[track_caller]
fn assert_diagnostic(output: &Output, marker: &str) {
    let stderr = std::str::from_utf8(&output.stderr).unwrap();
    assert!(stderr.contains(marker), "expected {marker:?} in {stderr:?}");
}

fn file_query<'a>(options: &[&'a str], text: &'a str) -> Vec<&'a str> {
    let mut args = vec!["query", "--input", "data.ttl"];
    args.extend_from_slice(options);
    args.push(text);
    args
}

#[test]
fn query_machine_payloads_and_status() {
    let f = Fixture::new();

    for execution in ["auto", "streaming"] {
        for (format, expected) in [
            ("json", SELECT_JSON),
            ("application/sparql-results+json", SELECT_JSON),
            ("csv", "s,o,missing\r\nurn:a,,\r\nurn:b,été,\r\n\n"),
            ("tsv", TSV),
            ("xml", XML),
        ] {
            f.payload(
                &file_query(&["--format", format, "--execution", execution], SELECT),
                expected,
            );
        }
    }
    f.payload(&file_query(&["--execution", "streaming"], SELECT), TSV);
    f.payload(&file_query(&["--format", "json"], ASK_ABSENT), FALSE_JSON);
    f.payload(
        &file_query(
            &["--format", "json"],
            "SELECT ?s WHERE { ?s <urn:absent> ?o }",
        ),
        "{\"head\":{\"vars\":[\"s\"]},\"results\":{\"bindings\":[]}}\n",
    );
    f.payload(
        &file_query(
            &["--format", "nt"],
            "CONSTRUCT { <urn:a> <urn:p> ?o } WHERE { <urn:a> <urn:p> ?o }",
        ),
        "<urn:a> <urn:p> \"\" .\n",
    );

    let timed = f.expect(
        &file_query(&["--format", "json", "--time"], SELECT),
        0,
        SELECT_JSON,
    );
    assert_diagnostic(&timed, " ms · plan ");
    f.failure(
        &file_query(&["--format", "json"], "bad"),
        1,
        "SPARQL syntax error",
    );
    f.failure(
        &file_query(&["--execution", "bad"], SELECT),
        2,
        "invalid value 'bad'",
    );
}

#[test]
fn query_native_json_records_rows_and_metadata() {
    let f = Fixture::new();
    let args = [
        "query",
        "--input",
        "data.ttl",
        "--format",
        "sparkles",
        "--execution",
        "streaming",
        SELECT,
    ];
    let native = f.run(&args);
    assert_status(&native, 0, &args);
    assert_channel(&native.stderr, "", &args);
    assert!(native.stdout.ends_with(b"\n"));
    let native: Value = serde_json::from_slice(&native.stdout).unwrap();
    assert_eq!(native["queryType"], "SELECT");
    assert_eq!(native["vars"], json!(["s", "o", "missing"]));
    assert_eq!(
        native["rows"],
        json!([
            [{"type":"uri","value":"urn:a"}, {"type":"literal","value":""}, null],
            [{"type":"uri","value":"urn:b"}, {"type":"literal","value":"été","xml:lang":"fr"}, null]
        ])
    );
    let meta = &native["meta"];
    assert_eq!(meta["status"], "complete");
    assert_eq!(meta["totalRows"], 2);
    assert_eq!(meta["sentRows"], 2);
    for stage in ["parseMs", "planMs", "execMs", "serializeMs", "totalMs"] {
        assert!(meta["timing"][stage].is_number(), "{meta}");
    }
    assert!(meta["plan"].is_object(), "{meta}");
    assert!(meta["memory"]["peakBytes"].is_u64(), "{meta}");
    assert!(meta["rowsProduced"].is_u64(), "{meta}");
}

#[test]
fn local_update_receipt_and_no_change_stay_on_stderr() {
    let f = Fixture::new();
    f.seed();
    f.write("change.ru", UPDATE);
    for (args, receipt) in [
        (
            &["update", "--store", "db", "--file", "change.ru"][..],
            "commit 2",
        ),
        (
            &["update", "--store", "db", UPDATE][..],
            "no change · head 2",
        ),
    ] {
        let output = f.expect(args, 0, "");
        assert_diagnostic(&output, receipt);
        f.local_ask(r#"ASK { <urn:c> <urn:p> "new" }"#, true);
    }
    f.failure(
        &["update", "--store", "db", "bad"],
        1,
        "SPARQL syntax error",
    );
    f.failure(
        &["update", UPDATE],
        2,
        "error: give either --store PATH or --server URL --dataset NAME",
    );
}

#[cfg(feature = "shacl")]
#[test]
fn local_update_validation_refusal_is_status_three() {
    let f = Fixture::new();
    f.seed();
    f.write(
        "shape.ttl",
        concat!(
            "@prefix sh: <http://www.w3.org/ns/shacl#> .\n",
            "<urn:shape> a sh:NodeShape ; sh:targetSubjectsOf <urn:blocked> ;\n",
            "  sh:property [ sh:path <urn:required> ; sh:minCount 1 ] .\n"
        ),
    );
    let args = [
        "config",
        "set",
        "validation",
        "--store",
        "db",
        "--mode",
        "reject",
        "--shapes",
        "shape.ttl",
    ];
    assert_status(&f.run(&args), 0, &args);
    f.failure(
        &[
            "update",
            "--store",
            "db",
            "INSERT DATA { <urn:d> <urn:blocked> 1 }",
        ],
        3,
        "SHACL validation failed: 1 blocking result",
    );
    f.local_ask("ASK { <urn:d> <urn:blocked> 1 }", false);
    assert_eq!(
        check_json(
            &f,
            &[
                "dataset", "verify", "--store", "db", "--format", "json", "--quick"
            ],
            0
        )["head"],
        1
    );
}

#[track_caller]
fn check_json(f: &Fixture, args: &[&str], code: i32) -> Value {
    let output = f.run(args);
    assert_status(&output, code, args);
    assert_channel(&output.stderr, "", args);
    assert!(output.stdout.ends_with(b"\n"));
    serde_json::from_slice(&output.stdout).unwrap()
}

/// Time measurements vary. Check their types and the shape of each section
/// without fixing the set of optional checks or their human summaries.
fn assert_report(report: &Value, root: &Path, status: &str, errors: u64, warnings: u64) {
    assert_eq!(Path::new(report["root"].as_str().unwrap()), root);
    assert_eq!(report["mode"], "quick");
    assert_eq!(report["status"], status);
    assert_eq!(report["errors"], errors);
    assert_eq!(report["warnings"], warnings);
    assert!(report["millis"].is_number(), "{report}");
    let sections = report["checks"].as_array().unwrap();
    assert!(!sections.is_empty());
    for section in sections {
        assert!(section["name"].is_string(), "{section}");
        assert!(section["summary"].is_string(), "{section}");
        assert!(section["millis"].is_number(), "{section}");
        assert!(
            section["errors"].is_u64() && section["warnings"].is_u64(),
            "{section}"
        );
        assert!(
            matches!(section["status"].as_str(), Some("ok" | "warning" | "error")),
            "{section}"
        );
    }
}

#[test]
fn check_json_distinguishes_clean_warnings_errors_and_usage() {
    let f = Fixture::new();
    f.seed();
    f.expect(&["dataset", "compact", "--store", "db"], 0, "");
    let args = [
        "dataset", "verify", "--store", "db", "--format", "json", "--quick",
    ];
    let clean = check_json(&f, &args, 0);
    assert_report(&clean, Path::new("db"), "ok", 0, 0);
    assert!(clean["datasetId"].as_str().is_some_and(|id| !id.is_empty()));
    let generation = fs::read_to_string(f.dir().join("db/CURRENT")).unwrap();
    let generation = generation.trim();
    assert_eq!(clean["generation"], generation);
    assert_eq!(clean["head"], 1);
    assert_eq!(clean["indexQuads"], 2);

    let leftover = f.dir().join("db").join(generation).join("tmp");
    fs::create_dir(&leftover).unwrap();
    let warning = check_json(&f, &args, 2);
    assert_report(&warning, Path::new("db"), "warning", 0, 1);
    assert_eq!(warning["datasetId"], clean["datasetId"]);
    let layout = &warning["checks"][0];
    assert_eq!(layout["name"], "layout");
    assert_eq!(layout["status"], "warning");
    assert_eq!(layout["issues"][0]["status"], "warning");
    assert_eq!(layout["issues"][0]["file"], format!("{generation}/tmp"));
    assert!(layout["issues"][0]["message"].is_string());
    assert!(leftover.is_dir(), "check removed the warning fixture");

    let broken = Path::new("catalog").join("databases").join("a-broken");
    fs::create_dir_all(f.dir().join(&broken)).unwrap();
    let good = broken.with_file_name("z-warning");
    fs::rename(f.dir().join("db"), f.dir().join(&good)).unwrap();
    f.failure(
        &[
            "dataset", "verify", "--input", "catalog", "--format", "json",
        ],
        2,
        "unexpected argument '--input'",
    );
    let catalog = check_json(
        &f,
        &[
            "dataset",
            "verify",
            "--data-dir",
            "catalog",
            "--format",
            "json",
            "--quick",
        ],
        1,
    );
    assert_eq!(catalog["status"], "error");
    let datasets = catalog["datasets"].as_array().unwrap();
    assert_eq!(datasets.len(), 2);
    assert_eq!(datasets[0]["name"], "a-broken");
    let report = &datasets[0]["report"];
    assert_report(report, &broken, "error", 1, 0);
    assert_eq!(report["checks"][0]["issues"][0]["file"], "CURRENT");
    assert_eq!(report["checks"][0]["issues"][0]["status"], "error");
    assert!(report["checks"][0]["issues"][0]["message"].is_string());
    assert_eq!(datasets[1]["name"], "z-warning");
    assert_report(&datasets[1]["report"], &good, "warning", 0, 1);
    f.failure(
        &[
            "dataset", "verify", "--store", "missing", "--format", "json",
        ],
        1,
        "checking missing",
    );
    f.failure(
        &["dataset", "verify", "--format", "json"],
        2,
        "required arguments",
    );
}

const MAPPING: &str = r#"prefixes:
  ex: http://ex.org/
mappings:
  person:
    sources:
      - [people.csv~csv]
    s: ex:person/$(id)
    po:
      - [ex:name, $(name)]
"#;
const MAPPED: &str = "<http://ex.org/person/1> <http://ex.org/name> \"Ann\" .\n";
const MAPPED_TURTLE: &str = concat!(
    "@prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .\n",
    "@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n",
    "@prefix ex: <http://ex.org/> .\n",
    "ex:person\\/1 ex:name \"Ann\" .\n"
);

#[test]
fn map_file_output_and_stored_write() {
    let f = Fixture::new();
    f.write("people.csv", "id,name\n1,Ann\n");
    f.write("map.yml", MAPPING);
    f.write(
        "missing-source.yml",
        &MAPPING.replace("people.csv", "absent.csv"),
    );
    {
        for (format, expected) in [("nq", MAPPED), ("nt", MAPPED), ("ttl", MAPPED_TURTLE)] {
            let out = f.expect(
                &["tools", "map", "render", "map.yml", "--format", format],
                0,
                expected,
            );
            assert_diagnostic(&out, "1 rows, 1 quads");
        }
        f.write("out.ttl", "keep until a successful render\n");
        let out = f.expect(
            &[
                "tools", "map", "render", "map.yml", "--format", "ttl", "-o", "out.ttl",
            ],
            0,
            "",
        );
        assert_diagnostic(&out, "1 rows, 1 quads");
        assert_eq!(
            fs::read(f.dir().join("out.ttl")).unwrap(),
            MAPPED_TURTLE.as_bytes()
        );
        let entries = || {
            let mut names: Vec<_> = fs::read_dir(f.dir())
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect();
            names.sort_unstable();
            names
        };
        let before = entries();
        let args = [
            "tools",
            "map",
            "render",
            "missing-source.yml",
            "-o",
            "out.ttl",
        ];
        f.failure(&args, 1, "absent.csv");
        assert_eq!(
            fs::read(f.dir().join("out.ttl")).unwrap(),
            MAPPED_TURTLE.as_bytes()
        );
        assert_eq!(entries(), before, "{args:?}");
    }

    let mapped = r#"ASK { <http://ex.org/person/1> <http://ex.org/name> "Ann" }"#;
    {
        f.seed();
        assert_status(
            &f.run(&[
                "graph", "mapping", "put", "people", "map.yml", "--store", "db",
            ]),
            0,
            &["graph", "mapping", "put"],
        );
        f.payload(
            &["graph", "mapping", "get", "people", "--store", "db"],
            MAPPING,
        );
        let preview = [
            "graph",
            "mapping",
            "apply",
            "people",
            "--store",
            "db",
            "--dry-run",
        ];
        assert_receipt(&f, &preview, "nothing committed (dry run)");
        f.local_ask(mapped, false);
        let apply = ["graph", "mapping", "apply", "people", "--store", "db"];
        assert_receipt(&f, &apply, "commit 2");
        f.local_ask(mapped, true);
        assert_receipt(&f, &apply, "nothing changed");
        fs::remove_dir_all(f.dir().join("db")).unwrap();
    }
    f.failure(
        &["graph", "mapping", "apply", "people"],
        2,
        "required arguments",
    );
    f.failure(
        &["graph", "mapping", "apply", "people", "--dry-run"],
        2,
        "required arguments",
    );
}

#[track_caller]
fn assert_receipt(f: &Fixture, args: &[&str], marker: &str) {
    let out = f.run(args);
    assert_status(&out, 0, args);
    assert_channel(&out.stderr, "", args);
    let stdout = std::str::from_utf8(&out.stdout).unwrap();
    assert!(stdout.contains(marker), "{args:?}: {stdout:?}");
}

//! Exercise the CLI report contracts through the installed command tree and real pipes.
use super::cli_update_support::{expect, run};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::process::{Command, Output, Stdio};

const INSERT: &str = "INSERT DATA { <urn:a> <urn:p> 1 }";
const SELECT: &str = "SELECT ?v ?missing WHERE { VALUES ?v { <urn:x> \"été\"@fr } }";
const BIN: &str = env!("CARGO_BIN_EXE_sparkles");

#[track_caller]
fn ok(dir: &Path, args: &[&str]) -> Output {
    let output = run(dir, None, args);
    expect(&output, 0);
    output
}

fn doc(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap()
}

fn lines(output: &Output) -> Vec<Value> {
    assert!(output.stdout.ends_with(b"\n"));
    std::str::from_utf8(&output.stdout)
        .unwrap()
        .lines()
        .map(|line| {
            let value: Value = serde_json::from_str(line).unwrap();
            assert_eq!(value["version"], 1);
            value
        })
        .collect()
}

#[test]
fn json_lines_preserve_terms_and_end_with_an_explicit_count() {
    let d = tempfile::tempdir().unwrap();
    for mode in ["streaming", "auto"] {
        let query = |q| {
            ok(
                d.path(),
                &[
                    "query",
                    "--execution",
                    mode,
                    "--format",
                    "jsonl",
                    "--time",
                    q,
                ],
            )
        };
        let output = query(SELECT);
        assert!(expect(&output, 0).contains("ms"));
        let rows = lines(&output);
        assert_eq!(rows.len(), 3);
        assert_eq!(
            rows[0]["value"],
            json!({"v":{"type":"uri","value":"urn:x"}})
        );
        assert_eq!(rows[1]["value"]["v"]["xml:lang"], "fr");
        assert_eq!(rows[2]["count"], 2);
        assert_eq!(rows[2]["outcome"], "complete");
        assert_eq!(lines(&query("SELECT ?s { ?s ?p ?o }"))[0]["count"], 0);
        assert_eq!(lines(&query("ASK {}"))[0]["value"], true);
        assert_eq!(
            lines(&query("CONSTRUCT { <urn:s> <urn:p> <urn:o> } WHERE {}"))[0]["value"],
            "<urn:s> <urn:p> <urn:o> ."
        );
    }
    let invalid = run(d.path(), None, &["query", "--format", "jsonl", "invalid"]);
    expect(&invalid, 1);
    assert!(invalid.stdout.is_empty());
}

#[test]
fn plans_are_distinct_from_answers_and_diagnostics() {
    let d = tempfile::tempdir().unwrap();
    for mode in ["auto", "streaming"] {
        let o = ok(
            d.path(),
            &[
                "query",
                "--execution",
                mode,
                "--explain",
                "--plan-format",
                "json",
                SELECT,
            ],
        );
        let plan = doc(&o);
        assert_eq!(plan["type"], "plan");
        assert_eq!(plan["version"], 1);
        assert!(plan["plan"].is_object());
        assert!(plan.get("results").is_none());
        assert!(o.stderr.is_empty());
    }
    let text = ok(
        d.path(),
        &["query", "--explain", "--plan-format", "text", SELECT],
    );
    assert!(String::from_utf8(text.stdout).unwrap().contains("est "));
    expect(
        &run(d.path(), None, &["query", "--plan-format", "json", SELECT]),
        2,
    );
}

#[test]
fn redirects_stream_all_rows_and_explicit_formats_win() {
    let d = tempfile::tempdir().unwrap();
    let query = format!("SELECT ?v {{ VALUES ?v {{ {} }} }}", "1 ".repeat(5000));
    let out = ok(d.path(), &["query", &query]);
    assert!(out.stdout.starts_with(b"?v\n"));
    assert_eq!(
        out.stdout,
        ok(d.path(), &["query", "--format", "tsv", &query]).stdout
    );
    assert_eq!(out.stdout.iter().filter(|&&b| b == b'\n').count(), 5002);
    let table = ok(d.path(), &["query", "--format", "text", SELECT]);
    assert!(table.stdout.starts_with(b"---"));
    assert_eq!(
        doc(&ok(d.path(), &["query", "--format", "json", SELECT]))["results"]["bindings"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[cfg(target_os = "linux")]
#[test]
fn terminal_preview_bounds_rows_and_explicit_output_is_complete() {
    // util-linux script gives the child a real terminal. No shell input comes from the fixture.
    let dir = tempfile::tempdir().unwrap();
    for (flags, term, rows, truncated) in [
        ("", "1 ", 50, true),
        ("--format tsv", "1 ", 50, false),
        ("", "UNDEF ", 20, false),
        ("", "UNDEF ", 21, true),
    ] {
        let q = format!("SELECT ?v {{ VALUES ?v {{ {} }} }}", term.repeat(rows));
        fs::write(dir.path().join("query.rq"), q).unwrap();
        let command = format!(r#""$SPARKLES_TEST_BIN" query {flags} --file query.rq 2>diagnostic"#);
        let result = Command::new("script")
            .args(["-qec", &command, "/dev/null"])
            .current_dir(dir.path())
            .env("SPARKLES_TEST_BIN", BIN)
            .env_remove("SPARKLES_SERVER")
            .env("SHELL", "/bin/sh")
            .output();
        if result
            .as_ref()
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        {
            return;
        }
        let output = result.unwrap();
        expect(&output, 0);
        let text = String::from_utf8(output.stdout).unwrap();
        if term == "UNDEF " {
            assert_eq!(text.lines().skip(1).collect::<Vec<_>>(), vec![""; 20]);
        } else {
            assert_eq!(
                text.lines().filter(|line| !line.is_empty()).count(),
                if truncated { 21 } else { rows + 1 },
                "{text}"
            );
        }
        assert_eq!(
            fs::read_to_string(dir.path().join("diagnostic"))
                .unwrap()
                .contains("truncated"),
            truncated,
            "{rows} rows of {term}"
        );
    }
}

#[test]
fn closing_the_read_end_is_quiet_for_query_and_discovery() {
    for args in [
        &["query", "--format", "jsonl", SELECT][..],
        &["query", "--format", "json", SELECT],
        &["query", "--explain", SELECT],
        &["help", "--all", "--format", "json"],
    ] {
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        let output = Command::new(BIN)
            .args(args)
            .env_remove("SPARKLES_SERVER")
            .stdout(Stdio::from(writer))
            .output()
            .unwrap();
        assert!(expect(&output, 0).is_empty(), "{args:?}");
    }
}

fn head(dir: &Path) -> Value {
    doc(&ok(
        dir,
        &["log", "--store", "db", "--format", "json", "--at", "head"],
    ))["head"]
        .clone()
}

#[test]
fn load_update_and_no_change_receipts_name_the_actual_branch() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    fs::write(p.join("data.ttl"), "<urn:s> <urn:p> 0 .").unwrap();
    let loaded = ok(
        p,
        &[
            "load",
            "--store",
            "db",
            "--create",
            "--receipt",
            "json",
            "data.ttl",
        ],
    );
    assert!(expect(&loaded, 0).contains("loaded"));
    assert_eq!(doc(&loaded)["receipt"]["commit"]["seq"], head(p));
    ok(p, &["branch", "create", "--store", "db", "review"]);
    let before = head(p);
    for (outcome, committed) in [("committed", true), ("noChange", false)] {
        let o = run(
            p,
            Some("invalid://ignored"),
            &[
                "update",
                "--store",
                "db",
                "--branch",
                "review",
                "--receipt",
                "jsonl",
                INSERT,
            ],
        );
        expect(&o, 0);
        let receipts = lines(&o);
        assert_eq!(receipts.len(), 1);
        let r = &receipts[0];
        assert_eq!(r["outcome"], outcome);
        assert_eq!(r["receipt"]["committed"], committed);
        assert_eq!(r["target"], "db");
        assert_eq!(r["branch"], "review");
        assert_eq!(head(p), before);
    }
    let preview = doc(&ok(
        p,
        &[
            "update",
            "--store",
            "db",
            "--dry-run",
            "--format",
            "json",
            INSERT,
        ],
    ));
    assert_eq!(preview["version"], 1);
    assert_eq!(preview["committed"], false);
    assert_eq!(head(p), before);
}

#[test]
fn partial_patch_and_initial_failure_have_different_exit_codes() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    fs::write(p.join("one.rdfp"), "A <urn:a> <urn:p> <urn:b> .\n").unwrap();
    fs::write(p.join("bad.rdfp"), "A <urn:a> .\n").unwrap();
    let output = run(
        p,
        None,
        &[
            "patch",
            "--store",
            "db",
            "--create",
            "--receipt",
            "jsonl",
            "one.rdfp",
            "bad.rdfp",
        ],
    );
    assert!(expect(&output, 4).contains("partial patch"));
    assert_eq!(lines(&output)[0]["receipt"]["commit"]["seq"], head(p));
    let before = head(p);
    let refused = run(
        p,
        None,
        &["patch", "--store", "db", "--receipt", "jsonl", "bad.rdfp"],
    );
    expect(&refused, 1);
    assert!(refused.stdout.is_empty());
    assert_eq!(head(p), before);
}

#[test]
fn commit_paging_uses_exclusive_boundaries_across_appends() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    let append = |i| {
        ok(
            p,
            &[
                "update",
                "--create",
                "--store",
                "db",
                &format!("INSERT DATA {{ <urn:{i}> <urn:p> 1 }}"),
            ],
        )
    };
    for i in 1..=4 {
        append(i);
    }
    for fmt in ["json", "jsonl"] {
        let empty = doc(&ok(
            p,
            &["log", "--store", "db", "--format", fmt, "--limit", "0"],
        ));
        assert_eq!(empty["more"], false);
        assert_eq!(empty["next"], Value::Null);
    }
    let page = doc(&ok(
        p,
        &["log", "--store", "db", "--format", "json", "--limit", "2"],
    ));
    assert_eq!(page["version"], 1);
    assert_eq!(page["next"]["before"], 3);
    append(5);
    let older = lines(&ok(
        p,
        &[
            "log", "--store", "db", "--format", "jsonl", "--limit", "2", "--before", "3",
        ],
    ));
    assert_eq!(older[0]["commit"]["seq"], 2);
    assert_eq!(older[1]["commit"]["seq"], 1);
    let newer = lines(&ok(
        p,
        &[
            "log", "--store", "db", "--format", "jsonl", "--limit", "2", "--after", "2",
        ],
    ));
    assert_eq!(newer[0]["commit"]["seq"], 3);
    assert_eq!(newer[2]["next"]["after"], 4);
    let history = run(
        p,
        None,
        &[
            "log",
            "--changes",
            "--store",
            "db",
            "--limit",
            "1",
            "--format",
            "jsonl",
        ],
    );
    assert!(expect(&history, 4).contains("change(s)"));
    let changes = lines(&history);
    assert_eq!(changes[0]["type"], "change");
    assert_eq!(changes[1]["outcome"], "partial");
    assert_eq!(changes[1]["truncated"], true);
}

#[cfg(feature = "memory")]
#[test]
fn skipped_memory_hook_does_not_commit_or_emit_a_receipt() {
    use std::io::Write;
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    ok(p, &["update", "--store", "db", "--create", INSERT]);
    let before = head(p);
    let mut child = Command::new(BIN)
        .current_dir(p)
        .env("HOME", p)
        .env("XDG_CONFIG_HOME", p)
        .env_remove("SPARKLES_SERVER")
        .args([
            "ai",
            "memory",
            "--store",
            "db",
            "sync",
            "--from-hook",
            "claude-code",
            "--quiet",
            "--format",
            "json",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let hook = json!({"cwd":p,"hook_event_name":"PostToolUse","tool_name":"Write","tool_input":{"file_path":"src/main.rs"}});
    child
        .stdin
        .take()
        .unwrap()
        .write_all(hook.to_string().as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    expect(&output, 0);
    assert!(output.stdout.is_empty());
    assert_eq!(head(p), before);
}

#[test]
fn discovery_matches_installed_help_aliases_and_completions() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    let output = run(
        p,
        Some("https://example.invalid/never-export-this"),
        &["help", "--all", "--format", "json"],
    );
    expect(&output, 0);
    assert!(!String::from_utf8_lossy(&output.stdout).contains("never-export-this"));
    let inventory = doc(&output);
    assert_eq!(inventory["version"], 1);
    assert_eq!(inventory["exitCodes"]["guardRefusal"], 3);
    assert_eq!(inventory["exitCodes"]["partial"], 4);
    let commands = inventory["commands"].as_array().unwrap();
    let lookup = |path: &[&str]| commands.iter().find(|item| item["path"] == json!(path));
    assert_eq!(
        lookup(&["graph", "reason", "explain"]).unwrap()["experimental"],
        true
    );
    assert_eq!(
        lookup(&["tools", "convert"]).unwrap()["experimental"],
        false
    );
    for item in commands {
        assert!(
            !item["flags"]
                .as_array()
                .unwrap()
                .iter()
                .any(|flag| matches!(
                    flag.as_str(),
                    Some("loc" | "data" | "out" | "results" | "bridge-dataset")
                ) || (flag == "json" && item["path"][0] != "catalog")),
            "{item}"
        );
    }
    for name in ["convert", "compare"] {
        assert_eq!(lookup(&["tools", name]).unwrap()["aliases"], json!([]));
    }
    for old in ["riot", "rdfdiff", "convert", "compare", "ping", "settings"] {
        assert!(lookup(&[old]).is_none(), "{old}");
    }
    assert_eq!(
        lookup(&["server", "ready"]).is_some(),
        cfg!(feature = "auth")
    );
    assert_eq!(
        lookup(&["index", "text", "dict"]).is_some(),
        cfg!(feature = "text-cjk-dict")
    );
    assert!(lookup(&["text-index"]).is_none());
    assert!(lookup(&["index", "text", "status"]).is_some());
    assert!(lookup(&["index", "geo", "status"]).is_some());
    assert!(lookup(&["index", "vector", "list"]).is_some());
    for path in [
        &["query"][..],
        &["config", "check"],
        &["backup"],
        &["branch", "list"],
        &["log"],
    ] {
        let command = lookup(path).unwrap();
        let help = ok(p, &[path, &["--help"]].concat());
        let text = String::from_utf8(help.stdout).unwrap();
        assert!(text.contains("--non-interactive"), "{path:?}");
        assert!(
            command["flags"]
                .as_array()
                .unwrap()
                .contains(&json!("non-interactive"))
        );
        if let Some(policy) = command["nonInteractive"].as_str() {
            assert!(text.contains(policy));
        }
    }
    let mut items = lines(&ok(p, &["help", "--all", "--format", "jsonl"]));
    let summary = items.pop().unwrap();
    assert_eq!(summary["exitCodes"], inventory["exitCodes"]);
    assert_eq!(&items, commands);
    let bash = String::from_utf8(ok(p, &["tools", "completions", "bash"]).stdout).unwrap();
    for s in [
        "sparkles__subcmd__graph__subcmd__stored",
        "--non-interactive",
        "--plan-format",
        "--receipt",
    ] {
        assert!(bash.contains(s), "{s}");
    }
}

#[test]
fn noninteractive_validation_runs_before_network_input_and_mutation() {
    use super::cli_update_support::HttpProbe;
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    let probe = HttpProbe::new(None);
    for args in [
        &[
            "--non-interactive",
            "config",
            "edit",
            "--dataset",
            "demo",
            "index",
        ][..],
        #[cfg(feature = "memory")]
        &[
            "--non-interactive",
            "ai",
            "graphrag",
            "--dataset",
            "demo",
            "build",
        ],
        #[cfg(feature = "memory")]
        &[
            "ai",
            "graphrag",
            "--dataset",
            "demo",
            "refresh",
            "--non-interactive",
        ],
        #[cfg(feature = "auth")]
        &["auth", "login", "--non-interactive", "--device"],
        #[cfg(feature = "auth")]
        &[
            "query",
            "--endpoint",
            &probe.url,
            "--user",
            "someone",
            "--non-interactive",
        ],
        #[cfg(feature = "auth")]
        &[
            "update",
            "--non-interactive",
            "--endpoint",
            &probe.url,
            "--user",
            "someone",
        ],
    ] {
        let out = run(p, Some(&probe.url), args);
        assert!(expect(&out, 2).contains("--non-interactive"), "{args:?}");
        assert!(out.stdout.is_empty());
    }
    for args in [
        &["update", "--receipt", "json", "--dataset", "demo", INSERT][..],
        &[
            "load",
            "--receipt",
            "bogus",
            "--dataset",
            "demo",
            "missing.ttl",
        ],
        &[
            "patch",
            "--receipt",
            "bogus",
            "--dataset",
            "demo",
            "missing.rdfp",
        ],
        &[
            "quota", "--store", "db", "--max-mb", "20", "--format", "bogus",
        ],
        &[
            "compaction",
            "--store",
            "db",
            "--set",
            "enabled=false",
            "--format",
            "bogus",
        ],
        &["log", "--store", "db", "--format", "bogus"],
    ] {
        expect(&run(p, Some(&probe.url), args), 2);
    }
    assert!(probe.finish().is_empty());
    assert!(!p.join("db").exists());
}

#[cfg(feature = "memory")]
#[test]
fn noninteractive_graphrag_accepts_explicit_confirmation_or_submission_only() {
    use super::cli_update_support::HttpProbe;
    let d = tempfile::tempdir().unwrap();
    for action in ["build", "refresh"] {
        for flag in ["--confirm", "--no-wait"] {
            let probe = HttpProbe::new(Some(("200 OK", r#"{"id":"example","state":"done"}"#)));
            let out = run(
                d.path(),
                Some(&probe.url),
                &[
                    "--non-interactive",
                    "ai",
                    "graphrag",
                    "--dataset",
                    "demo",
                    action,
                    flag,
                ],
            );
            let requests = probe.finish();
            expect(&out, 0);
            let submit = requests
                .iter()
                .find(|r| r.line.starts_with("POST "))
                .unwrap();
            assert!(
                submit
                    .line
                    .contains(&format!("/api/v1/datasets/demo/ai/graphrag/{action} "))
            );
            assert_eq!(
                serde_json::from_slice::<Value>(&submit.body).unwrap()["confirm"],
                flag == "--confirm"
            );
            assert_eq!(
                requests.iter().any(|r| r.line.contains("/tasks/")),
                flag == "--confirm"
            );
        }
    }
}

#[test]
fn local_administration_and_legacy_backup_round_trip() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    ok(
        p,
        &[
            "--non-interactive",
            "update",
            "--create",
            "--store",
            "db",
            INSERT,
        ],
    );
    let local = |cmd: &[&str], extra: &[&str]| {
        let args = [cmd, &["--store", "db", "--format", "json"][..], extra].concat();
        let output = run(p, Some("invalid://ignored"), &args);
        expect(&output, 0);
        let j = doc(&output);
        assert_eq!(j["version"], 1);
        j
    };
    assert_eq!(
        local(&["config", "set", "quota"], &["--max-mb", "256"])["maxBytes"],
        256 << 20
    );
    assert_eq!(
        local(&["config", "reset", "--yes", "quota"], &[])["source"],
        "default"
    );
    assert_eq!(
        local(
            &["config", "set", "compaction"],
            &["--set", "enabled=false"]
        )["state"],
        "off"
    );
    assert_eq!(
        local(&["config", "reset", "--yes", "compaction"], &[])["own"],
        json!({})
    );
    assert_eq!(local(&["dataset", "verify"], &["--quick"])["status"], "ok");
    let dump = ok(p, &["dump", "--store", "db"]).stdout;
    assert!(String::from_utf8_lossy(&dump).contains("urn:a"));
    ok(
        p,
        &[
            "dump",
            "--store",
            "db",
            "--output-dir",
            "backups",
            "--compress",
            "none",
        ],
    );
    let file = fs::read_dir(p.join("backups"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    ok(
        p,
        &[
            "load",
            "--create",
            "--store",
            "restored",
            file.to_str().unwrap(),
        ],
    );
    assert_eq!(ok(p, &["dump", "--store", "restored"]).stdout, dump);
}

#[cfg(feature = "auth")]
#[test]
fn health_probe_quiet_mode_preserves_status_and_path() {
    use super::cli_update_support::HttpProbe;
    for (status, exit) in [("200 OK", 0), ("503 Service Unavailable", 1)] {
        let p = tempfile::tempdir().unwrap();
        let probe = HttpProbe::new(Some((status, "{}")));
        let out = run(
            p.path(),
            None,
            &["server", "ready", "--server", &probe.url, "--quiet"],
        );
        assert!(expect(&out, exit).is_empty());
        assert!(out.stdout.is_empty());
        assert_eq!(
            probe.finish()[0].line.trim(),
            "GET /api/v1/server/ready HTTP/1.1"
        );
    }
}

#[test]
fn diff_reports_stream_changes_and_keep_the_same_commit_range() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    ok(p, &["update", "--store", "db", "--create", INSERT]);
    ok(
        p,
        &[
            "update",
            "--store",
            "db",
            "DELETE DATA { <urn:a> <urn:p> 1 }; INSERT DATA { <urn:b> <urn:p> 2 }",
        ],
    );
    let diff = |format| {
        ok(
            p,
            &[
                "diff", "--store", "db", "--from", "1", "--to", "2", "--format", format,
            ],
        )
    };
    let whole = doc(&diff("json"));
    let streamed = lines(&diff("jsonl"));
    assert_eq!(whole["version"], 1);
    assert_eq!(whole["added"], 1);
    assert_eq!(whole["removed"], 1);
    assert_eq!(streamed.len(), 3);
    for (record, quad) in streamed.iter().zip(whole["quads"].as_array().unwrap()) {
        for field in ["op", "subject", "predicate", "object", "graph"] {
            assert_eq!(record[field], quad[field]);
        }
    }
    for field in ["from", "to", "added", "removed", "method"] {
        assert_eq!(streamed.last().unwrap()[field], whole[field]);
    }
}

#[cfg(feature = "shacl")]
#[test]
fn a_guard_refusal_never_emits_a_success_receipt() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    ok(p, &["update", "--store", "db", "--create", INSERT]);
    fs::write(p.join("shape.ttl"),"@prefix sh: <http://www.w3.org/ns/shacl#> . <urn:shape> a sh:NodeShape ; sh:targetSubjectsOf <urn:blocked> ; sh:property [ sh:path <urn:required> ; sh:minCount 1 ] .").unwrap();
    ok(
        p,
        &[
            "config",
            "set",
            "validation",
            "--store",
            "db",
            "--mode",
            "reject",
            "--shapes",
            "shape.ttl",
        ],
    );
    let before = head(p);
    fs::write(p.join("bad.rdfp"), "A <urn:s> <urn:blocked> <urn:v> .\n").unwrap();
    for args in [
        &[
            "update",
            "--store",
            "db",
            "--receipt",
            "json",
            "INSERT DATA { <urn:s> <urn:blocked> 1 }",
        ][..],
        &["patch", "--store", "db", "--receipt", "jsonl", "bad.rdfp"],
    ] {
        let out = run(p, None, args);
        assert!(expect(&out, 3).contains("SHACL"));
        assert!(out.stdout.is_empty());
        assert_eq!(head(p), before);
    }
    fs::write(p.join("good.rdfp"), "A <urn:s> <urn:allowed> <urn:v> .\n").unwrap();
    let out = run(
        p,
        None,
        &[
            "patch",
            "--store",
            "db",
            "--receipt",
            "jsonl",
            "good.rdfp",
            "bad.rdfp",
        ],
    );
    let diagnostic = expect(&out, 4);
    assert!(diagnostic.contains("partial patch"), "{diagnostic}");
    assert!(
        diagnostic.contains("MinCountConstraintComponent at urn:s"),
        "{diagnostic}"
    );
    let receipts = lines(&out);
    assert_eq!(receipts.len(), 1);
    assert_eq!(receipts[0]["receipt"]["commit"]["seq"], head(p));
}

#[test]
fn describe_limits_are_not_reported_as_complete() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    fs::write(p.join("data.ttl"), "<urn:s> <urn:p> 1, 2, 3 .").unwrap();
    for mode in ["streaming", "auto"] {
        let out = run(
            p,
            None,
            &[
                "query",
                "--input",
                "data.ttl",
                "--format",
                "jsonl",
                "--execution",
                mode,
                "--describe-max-triples",
                "1",
                "DESCRIBE <urn:s>",
            ],
        );
        expect(&out, 4);
        let parts = lines(&out);
        assert_eq!(parts.last().unwrap()["outcome"], "partial");
    }
}

#[test]
fn closed_dump_pipe_is_quiet_but_a_lost_write_receipt_fails() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    let closed = |args: &[&str]| {
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        Command::new(BIN)
            .current_dir(p)
            .args(args)
            .env_remove("SPARKLES_SERVER")
            .env("RUST_LOG", "off")
            .stdout(Stdio::from(writer))
            .output()
            .unwrap()
    };
    let out = closed(&[
        "update",
        "--create",
        "--store",
        "db",
        "--receipt",
        "json",
        INSERT,
    ]);
    assert!(expect(&out, 1).contains("check the commit log"));
    assert_eq!(head(p), 1);
    let dump = closed(&["dump", "--store", "db"]);
    assert!(!expect(&dump, 0).contains("Broken pipe"));
}

#[cfg(feature = "memory")]
#[test]
fn query_recognizes_result_media_types() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    ok(p, &["update", "--store", "db", "--create", INSERT]);
    fs::write(p.join("ask.rq"), "ASK {}").unwrap();
    let query = |name| {
        run(
            p,
            None,
            &[
                "query", "--store", "db", "--file", "ask.rq", "--format", name,
            ],
        )
    };
    let accepted = query("application/sparql-results+json");
    expect(&accepted, 0);
    assert_eq!(doc(&accepted)["boolean"], true);
    for name in ["bogus", "text/unknown"] {
        let refused = query(name);
        let diagnostic = expect(&refused, 2);
        assert!(diagnostic.contains("--format"), "{diagnostic}");
    }
}

#[test]
fn bare_ask_keeps_legacy_boolean_output_even_on_a_pipe() {
    let d = tempfile::tempdir().unwrap();
    for (query, answer) in [("ASK {}", "yes"), ("ASK { ?s ?p ?o }", "no")] {
        let output = ok(d.path(), &["query", query]);
        assert_eq!(String::from_utf8(output.stdout).unwrap().trim(), answer);
    }
}

#[cfg(feature = "auth")]
#[test]
fn live_json_lines_separate_terminal_errors_and_partial_results() {
    use super::cli_update_support::HttpProbe;
    let d = tempfile::tempdir().unwrap();
    for (events, status) in [
        ("event: error\ndata: {\"error\":\"refused\"}\n\n", 1),
        (
            "event: snapshot\ndata: {\"commit\":1,\"rows\":[],\"more\":true}\n\n",
            4,
        ),
        (
            "event: reset\ndata: {\"commit\":1,\"rows\":[],\"more\":true}\n\n",
            4,
        ),
        (
            "event: snapshot\ndata: {\"commit\":1,\"rows\":[],\"more\":true}\n\nevent: snapshot\ndata: {\"commit\":1,\"rows\":[],\"more\":false}\n\n",
            0,
        ),
        (
            "event: snapshot\ndata: {\"commit\":1,\"value\":true}\n\nevent: error\ndata: {\"error\":\"stopped\"}\n\n",
            4,
        ),
        (
            "event: snapshot\ndata: {\"commit\":1,\"value\":true}\n\nevent: diff\ndata: {",
            4,
        ),
    ] {
        let probe = HttpProbe::with_content_type(Some(("200 OK", events)), "text/event-stream");
        let output = run(
            d.path(),
            Some(&probe.url),
            &[
                "query",
                "--live",
                "--dataset",
                "demo",
                "--format",
                "jsonl",
                "ASK {}",
            ],
        );
        assert_eq!(probe.finish().len(), 1);
        let diagnostic = expect(&output, status);
        if status == 1 {
            assert!(output.stdout.is_empty());
            assert!(diagnostic.contains("refused"));
        } else if status == 0 {
            let records = lines(&output);
            assert_eq!(records.len(), 2);
            assert_eq!(records[1]["data"]["more"], false);
        } else {
            assert!(diagnostic.contains("partial live query"));
            let records = lines(&output);
            assert_eq!(records.len(), 1);
            assert_eq!(
                records[0]["event"],
                if events.starts_with("event: reset") {
                    "reset"
                } else {
                    "snapshot"
                }
            );
            assert_eq!(records[0]["data"]["commit"], 1);
        }
    }
}

#[test]
fn preview_rejects_persistent_settings_before_open() {
    let temp = tempfile::tempdir().unwrap();
    for cmd in ["load", "patch"] {
        let out = run(
            temp.path(),
            None,
            &[
                cmd,
                "--store",
                "missing",
                "--dry-run",
                "--commit-digests",
                "--format",
                "json",
                "missing.nt",
            ],
        );
        assert!(expect(&out, 2).contains("persistent setting"));
        assert!(!temp.path().join("missing").exists());
    }
}

#[cfg(feature = "ontology")]
#[test]
fn owl_preview_never_publishes_files() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fs::write(
        dir.join("in.ofn"),
        "Ontology( Declaration(Class(<urn:A>)) )",
    )
    .unwrap();
    for existing in [false, true] {
        let path = dir.join("result.ofn");
        if existing {
            fs::write(&path, "keep").unwrap();
        }
        let out = run(
            dir,
            None,
            &[
                "graph",
                "reason",
                "run",
                "--profile",
                "owl-el",
                "--file",
                "in.ofn",
                "--output",
                "result.ofn",
                "--dry-run",
                "--yes",
            ],
        );
        assert!(expect(&out, 2).contains("unsupported-preview"));
        assert_eq!(
            fs::read_to_string(path).ok().as_deref(),
            existing.then_some("keep")
        );
    }
}

#[test]
fn invalid_catalog_query_leaves_directory_untouched() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let out = run(
        dir,
        None,
        &[
            "query",
            "--data-dir",
            ".",
            "--dataset",
            "books",
            "--invalid",
        ],
    );
    assert!(expect(&out, 2).contains("--invalid"));
    assert_eq!(fs::read_dir(dir).unwrap().count(), 0);
}

#[test]
fn preview_batch_merge_and_partial_receipts() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fs::write(dir.join("a.nt"), "<urn:a> <urn:p> <urn:b> .\n").unwrap();
    fs::write(dir.join("one.rdfp"), "A <urn:c> <urn:p> <urn:b> .\n").unwrap();
    fs::write(dir.join("two.rdfp"), "A <urn:d> <urn:p> <urn:b> .\n").unwrap();
    fs::write(dir.join("bad.rdfp"), "bad\n").unwrap();
    let check = |args: &[&str], command: &str, status: &str, code: i32| {
        let out = run(
            dir,
            None,
            &[args, &["--store", "db", "--format", "json"]].concat(),
        );
        expect(&out, code);
        let v = doc(&out);
        assert_eq!(v["version"], 1);
        assert_eq!(v["status"], status);
        assert_eq!(v["command"], command);
        if code == 0 {
            assert!(out.stderr.is_empty(), "{out:?}");
        } else {
            assert_eq!(
                serde_json::from_slice::<Value>(&out.stderr).unwrap()["code"],
                status
            );
        }
    };
    check(&["load", "--create", "a.nt"], "load", "ok", 0);
    check(&["load", "--dry-run", "a.nt"], "load", "preview", 0);
    check(&["patch", "--dry-run", "one.rdfp"], "patch", "preview", 0);
    check(&["patch", "one.rdfp", "bad.rdfp"], "patch", "partial", 4);
    check(&["patch", "one.rdfp", "two.rdfp"], "patch", "ok", 0);
    ok(dir, &["branch", "create", "topic", "--store", "db"]);
    check(
        &["branch", "merge", "topic", "--dry-run"],
        "branch merge",
        "preview",
        0,
    );
    check(&["branch", "merge", "topic"], "branch merge", "ok", 0);
}

#[test]
fn stdout_and_conversion_formats_are_independent() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fs::write(dir.join("a.ttl"), "<urn:a> <urn:p> <urn:b> .\n").unwrap();
    ok(dir, &["load", "--store", "db", "--create", "a.ttl"]);
    let out = ok(dir, &["dump", "--store", "db", "--output", "-"]);
    assert!(!out.stdout.is_empty());
    for (syntax, text) in [
        ("ttl", "<urn:a> <urn:p> <urn:b> .\n"),
        ("csv", "a,b\n1,2\n"),
        ("tsv", "a\tb\n1\t2\n"),
    ] {
        fs::write(dir.join("source"), text).unwrap();
        let out = ok(
            dir,
            &[
                "tools",
                "convert",
                "source",
                "--input-format",
                syntax,
                "--output-format",
                "nt",
                "--output",
                "data.nt",
            ],
        );
        assert!(out.stdout.is_empty());
        assert!(!fs::read(dir.join("data.nt")).unwrap().is_empty());
    }
    let quads = ok(
        dir,
        &[
            "tools",
            "convert",
            "--input",
            "source",
            "--input-format",
            "tsv",
            "--output-format",
            "nq",
            "--graph",
            "urn:g",
            "--output",
            "-",
        ],
    );
    assert!(String::from_utf8_lossy(&quads.stdout).contains("<urn:g>"));
    assert!(!dir.join("-").exists());
}

#[cfg(all(
    feature = "auth",
    feature = "shacl",
    feature = "shex",
    feature = "reasoning"
))]
#[test]
fn remote_validation_explanation_and_dataset_routes() {
    use super::cli_update_support::HttpProbe;
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fs::write(dir.join("shapes.ttl"), "").unwrap();
    fs::write(dir.join("s.shex"), "<urn:S> {}").unwrap();
    expect(
        &run(
            dir,
            None,
            &["graph", "validate", "shacl", "--shapes", "shapes.ttl"],
        ),
        2,
    );
    for (args, path) in [
        (
            &["graph", "validate", "shacl", "--shapes", "shapes.ttl"][..],
            "POST /api/v1/datasets/books/validation/shacl",
        ),
        (
            &[
                "graph", "validate", "shex", "--schema", "s.shex", "--node", "<urn:x>", "--shape",
                "<urn:S>",
            ],
            "POST /api/v1/datasets/books/validation/shex",
        ),
        (
            &[
                "graph",
                "reason",
                "explain",
                "--why",
                "<urn:a> <urn:p> <urn:b>",
            ],
            "POST /api/v1/datasets/books/reasoning/explain",
        ),
        (&["dataset", "stats"], "GET /api/v1/datasets/books/stats"),
        (
            &["index", "text", "status"],
            "GET /api/v1/datasets/books/indexes/text",
        ),
        (
            &["branch", "snapshot", "list"],
            "GET /api/v1/datasets/books/snapshots",
        ),
        (&["graph", "schema"], "GET /api/v1/datasets/books/schema"),
        (
            &["dataset", "delete", "--yes"],
            "DELETE /api/v1/datasets/books",
        ),
    ] {
        let server = HttpProbe::new(Some((
            "200 OK",
            r#"{"conforms":true,"mode":"why","entailed":true,"trees":[{"kind":"asserted","graph":"default",
                "triple":{"s":{"type":"uri","value":"urn:a"},"p":{"type":"uri","value":"urn:p"},"o":{"type":"uri","value":"urn:b"}}}]}"#,
        )));
        ok(
            dir,
            &[
                args,
                &[
                    "--server",
                    &server.url,
                    "--dataset",
                    "books",
                    "--format",
                    "json",
                ],
            ]
            .concat(),
        );
        let requests = server.finish();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].line.starts_with(path), "{requests:?}");
    }
}

#[cfg(all(feature = "ontology", feature = "shex", feature = "shacl"))]
#[test]
fn offline_variants_ignore_remote_environment_and_errors_are_structured() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fs::write(
        dir.join("in.ofn"),
        "Ontology( Declaration(Class(<urn:A>)) )",
    )
    .unwrap();
    fs::write(dir.join("server.toml"), r#"{"version":1}"#).unwrap();
    fs::write(dir.join("shapes.ttl"), "").unwrap();
    fs::write(dir.join("s.shex"), "<urn:S> {}").unwrap();
    for args in [
        &["config", "check", "--config", "server.toml"][..],
        &["graph", "ontology", "check", "in.ofn"],
        &["graph", "ontology", "check", "--format", "json", "in.ofn"],
        &[
            "graph",
            "reason",
            "run",
            "--profile",
            "owl-el",
            "--file",
            "in.ofn",
        ],
        &[
            "graph",
            "validate",
            "shacl",
            "--parse-only",
            "--file",
            "shapes.ttl",
        ],
        &[
            "graph",
            "validate",
            "shex",
            "--parse-only",
            "--file",
            "s.shex",
        ],
    ] {
        let out = Command::new(BIN)
            .current_dir(dir)
            .env("SPARKLES_SERVER", "http://127.0.0.1:1")
            .env("SPARKLES_DATASET", "books")
            .args(args)
            .output()
            .unwrap();
        expect(&out, 0);
    }
    fs::write(dir.join("bad.shex"), "<urn:S> {").unwrap();
    for args in [
        &[
            "graph", "validate", "shex", "--store", "db", "--schema", "bad.shex", "--node",
            "<urn:x>",
        ][..],
        &[
            "graph",
            "reason",
            "explain",
            "--store",
            "db",
            "--why",
            "x",
            "--max-trees",
            "0",
        ],
    ] {
        let out = run(dir, None, &[args, &["--format", "json"]].concat());
        let error: Value = serde_json::from_str(expect(&out, 2)).unwrap();
        for key in ["code", "error", "hint"] {
            assert!(error[key].is_string());
        }
    }
}

#[cfg(feature = "backup")]
#[test]
fn breaking_a_repository_lock_requires_confirmation_in_both_spellings() {
    let dir = tempfile::tempdir().unwrap();
    for flags in [&["--break", "ID"][..], &["--break=ID"]] {
        let args = [
            &["--non-interactive", "backup", "repo", "locks", "repo"][..],
            flags,
        ]
        .concat();
        let out = run(dir.path(), None, &args);
        assert!(expect(&out, 1).contains("confirmation required"), "{out:?}");
    }
}

#[test]
fn load_checks_literal_dash_paths_before_opening_the_catalog() {
    let dir = tempfile::tempdir().unwrap();
    let catalog = dir.path().join("catalog");
    fs::create_dir(&catalog).unwrap();
    fs::create_dir(dir.path().join("-")).unwrap();
    fs::write(dir.path().join("books.csv"), "title\nSparkles\n").unwrap();
    let load = &["load", "--data-dir", "catalog", "--dataset", "books"][..];
    for flag in ["--mapping", "--template"] {
        for inputs in [
            &["books.csv"][..],
            &["--input-format", "nt", "-", "books.csv"],
        ] {
            let out = run(dir.path(), None, &[load, &[flag, "-"], inputs].concat());
            assert!(
                expect(&out, 1).contains("-: expected a regular file"),
                "{out:?}"
            );
            assert!(out.stdout.is_empty());
            assert_eq!(fs::read_dir(&catalog).unwrap().count(), 0);
        }
    }
}

#[test]
fn missing_load_inputs_leave_catalog_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let load = &["load", "--data-dir", ".", "--dataset", "books"][..];
    for (files, error) in [
        (&[][..], "no files given"),
        (&["missing.ttl"], "missing.ttl"),
    ] {
        let out = run(dir.path(), None, &[load, files].concat());
        assert!(expect(&out, 1).contains(error), "{out:?}");
        assert!(out.stdout.is_empty());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}

#[cfg(feature = "ontology")]
#[test]
fn owl_ql_json_errors_have_no_prose_prefix() {
    let dir = tempfile::tempdir().unwrap();
    let out = run(
        dir.path(),
        None,
        &[
            "graph",
            "reason",
            "run",
            "--profile",
            "owl-ql",
            "--file",
            "missing.ofn",
            "--format",
            "json",
        ],
    );
    let error: Value = serde_json::from_str(expect(&out, 1)).unwrap();
    assert!(error["error"].as_str().unwrap().contains("missing.ofn"));
}

#[cfg(feature = "auth")]
#[test]
fn remote_archive_import_streams_file_or_stdin_to_named_destination() {
    use super::cli_update_support::HttpProbe;
    let dir = tempfile::tempdir().unwrap();
    let bytes = b"archive\x00\xff";
    fs::write(dir.path().join("data.archive"), bytes).unwrap();
    for file in ["data.archive", "-"] {
        let server = HttpProbe::new(Some(("202 Accepted", r#"{"id":"job"}"#)));
        let args = [
            "dataset",
            "archive",
            "import",
            "--server",
            &server.url,
            "--dataset",
            "books",
            "--file",
            file,
            "--to",
            "copy",
        ];
        let out = if file == "-" {
            super::common::run_stdin_in(dir.path(), &args, bytes)
        } else {
            run(dir.path(), None, &args)
        };
        expect(&out, 0);
        let requests = server.finish();
        assert_eq!(requests.len(), 1);
        let request = &requests[0];
        assert_eq!(
            request.line.trim(),
            "POST /api/v1/datasets/books/clone?name=copy HTTP/1.1"
        );
        assert!(
            request
                .headers
                .iter()
                .any(|h| h == "content-type: application/vnd.sparkles.export")
        );
        assert_eq!(request.body, bytes);
    }
}

#[cfg(feature = "auth")]
#[test]
fn remote_snapshot_history_reads_retention_settings() {
    use super::cli_update_support::HttpProbe;
    let dir = tempfile::tempdir().unwrap();
    let server = HttpProbe::new(Some(("200 OK", "{}")));
    ok(
        dir.path(),
        &[
            "branch",
            "snapshot",
            "history",
            "--server",
            &server.url,
            "--dataset",
            "books",
        ],
    );
    let requests = server.finish();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].line.trim(),
        "GET /api/v1/datasets/books/settings/retention HTTP/1.1"
    );
}

/// A server refuses an explanation with `404 no-visible-derivation` or `422
/// reasoning-budget`, which are answers with the exit codes of a local run. Another 404 is
/// a missing dataset, and a 200 that holds no explanation is an error.
#[cfg(all(feature = "auth", feature = "reasoning"))]
#[test]
fn cli_remote_explanations_keep_the_exit_codes_of_a_local_run() {
    use super::cli_update_support::HttpProbe;
    let dir = tempfile::tempdir().unwrap();
    let explain = |status, body, question: &str, format: &str| {
        let server = HttpProbe::new(Some((status, body)));
        let out = run(
            dir.path(),
            None,
            &[
                "graph",
                "reason",
                "explain",
                "--server",
                &server.url,
                "--dataset",
                "books",
                question,
                "<urn:a> <urn:p> <urn:b>",
                "--format",
                format,
            ],
        );
        assert_eq!(server.finish().len(), 1);
        let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
        (out.status.code(), text(&out.stdout), text(&out.stderr))
    };

    let none = r#"{"error":"no derivation from facts you can read was found","code":"no-visible-derivation"}"#;
    let (code, out, err) = explain("404 Not Found", none, "--why", "text");
    assert_eq!(code, Some(1), "{err}");
    assert_eq!(
        out,
        "<urn:a> <urn:p> <urn:b>\n└─ no derivation from facts you can read was found\n"
    );
    assert_eq!(err, "");
    let (code, out, err) = explain("404 Not Found", none, "--why", "json");
    assert_eq!(code, Some(1), "{err}");
    let answer: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(answer, serde_json::json!({"mode":"why","entailed":false}));
    assert_eq!(err, "");

    for body in [
        r#"{"error":"no such dataset"}"#,
        r#"{"error":"no such dataset","code":"not-found"}"#,
        "not found",
    ] {
        let (code, out, err) = explain("404 Not Found", body, "--why", "text");
        assert_eq!((code, out.as_str()), (Some(1), ""), "{err}");
        assert!(err.contains("no such dataset: /books"), "{err}");
    }

    let budget = r#"{"error":"the search passed 10 steps","code":"reasoning-budget"}"#;
    for question in ["--why", "--why-not"] {
        let (code, out, err) = explain("422 Unprocessable Entity", budget, question, "text");
        assert_eq!((code, out.as_str()), (Some(2), ""), "{err}");
        assert!(err.contains("the search passed 10 steps"), "{err}");
        assert!(!err.contains("422"), "{err}");
    }
    let other = r#"{"error":"bad profile","code":"unsupported-profile"}"#;
    let (code, _, err) = explain("422 Unprocessable Entity", other, "--why", "text");
    assert_eq!(code, Some(1), "{err}");
    assert!(err.contains("bad profile"), "{err}");

    for (question, body) in [
        ("--why", "{}"),
        ("--why", ""),
        ("--why", "null"),
        ("--why", r#"{"status":"ok"}"#),
        ("--why", r#"{"mode":"why","entailed":true}"#),
        ("--why-not", "{}"),
        ("--why-not", r#"{"mode":"whyNot","entailed":false}"#),
        // a nested field of the wrong type is no empty list
        (
            "--why",
            r#"{"mode":"why","entailed":true,"trees":[{"kind":"derived","triple":{"s":{"type":"uri","value":"urn:a"},"p":{"type":"uri","value":"urn:p"},"o":{"type":"uri","value":"urn:b"}},"premises":"invalid"}]}"#,
        ),
        (
            "--why",
            r#"{"mode":"why","entailed":true,"trees":[{"kind":"derived","triple":{"s":{"type":"uri","value":"urn:a"},"p":{"type":"uri","value":"urn:p"},"o":{"type":"uri","value":"urn:b"}},"premises":[{"kind":"derived","triple":{"s":{"type":"uri","value":"urn:a"},"p":{"type":"uri","value":"urn:p"},"o":{"type":"uri","value":"urn:b"}},"premises":{}}]}]}"#,
        ),
        (
            "--why",
            r#"{"mode":"why","entailed":true,"trees":[{"kind":"derived","relation":{"name":"near","args":false}}]}"#,
        ),
        (
            "--why-not",
            r#"{"mode":"whyNot","entailed":false,"complete":true,"hypotheses":[{"missing":[{"s":{"type":"uri","value":"urn:a"},"p":{"type":"uri","value":"urn:p"},"o":{"type":"uri","value":"urn:b"}}],"placeholders":"y1","tree":{"kind":"derived","triple":{"s":{"type":"uri","value":"urn:a"},"p":{"type":"uri","value":"urn:p"},"o":{"type":"uri","value":"urn:b"}}}}]}"#,
        ),
        (
            "--why-not",
            r#"{"mode":"whyNot","entailed":false,"complete":true,"hypotheses":[{"missing":[{"s":{"type":"uri","value":"urn:a"},"p":{"type":"uri","value":"urn:p"},"o":{"type":"uri","value":"urn:b"}}],"tree":{"kind":"derived","triple":{"s":{"type":"uri","value":"urn:a"},"p":{"type":"uri","value":"urn:p"},"o":{"type":"uri","value":"urn:b"}},"premises":false}}]}"#,
        ),
        (
            "--why-not",
            r#"{"mode":"whyNot","entailed":true,"hypotheses":[{"missing":false}]}"#,
        ),
        (
            "--why-not",
            r#"{"mode":"whyNot","entailed":false,"complete":true,"hypotheses":[],"rules":[null]}"#,
        ),
    ] {
        for format in ["text", "json"] {
            let (code, out, err) = explain("200 OK", body, question, format);
            assert_eq!((code, out.as_str()), (Some(1), ""), "{body}: {err}");
            assert!(!err.is_empty(), "{body}");
        }
    }
}

#[cfg(all(feature = "auth", feature = "reasoning"))]
#[test]
fn remote_diagnostics_preserve_scope_and_result_status() {
    use super::cli_update_support::HttpProbe;
    let dir = tempfile::tempdir().unwrap();
    for (body, code) in [
        (r#"{"status":"none-found"}"#, 0),
        (r#"{"status":"violations-found"}"#, 1),
        (r#"{"status":"incomplete"}"#, 2),
        (
            r#"{"status":"violations-found","justificationsComplete":false}"#,
            2,
        ),
    ] {
        let server = HttpProbe::new(Some(("200 OK", body)));
        let out = run(
            dir.path(),
            None,
            &[
                "graph",
                "reason",
                "diagnostics",
                "--server",
                &server.url,
                "--dataset",
                "books",
                "--format",
                "json",
                "--checks",
                "disjoint-classes,nothing-member",
                "--limit",
                "3",
                "--graph",
                "default",
                "--graph",
                "urn:g&x",
                "--closure",
                "none",
                "--no-inferences",
                "--justify",
                "--max-checks",
                "12",
                "--timeout",
                "0.5",
            ],
        );
        expect(&out, code);
        assert_eq!(doc(&out), serde_json::from_str::<Value>(body).unwrap());
        let requests = server.finish();
        assert_eq!(requests.len(), 1);
        let path = requests[0].line.split_whitespace().nth(1).unwrap();
        let url = reqwest::Url::parse(&format!("http://localhost{path}")).unwrap();
        assert_eq!(url.path(), "/api/v1/datasets/books/reasoning/diagnostics");
        let pairs: Vec<_> = url.query_pairs().collect();
        for (key, value) in [
            ("checks", "disjoint-classes,nothing-member"),
            ("limit", "3"),
            ("graph", "default"),
            ("graph", "urn:g&x"),
            ("closure", "none"),
            ("reasoning", "false"),
            ("justify", "true"),
            ("maxChecks", "12"),
            ("timeout", "0.5"),
        ] {
            assert!(pairs.contains(&(key.into(), value.into())), "{pairs:?}");
        }
    }
}

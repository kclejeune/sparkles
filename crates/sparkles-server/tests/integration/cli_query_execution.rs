//! `sparkles query` and the execution mode: without `--execution`, a local query with a
//! machine-readable format runs in automatic mode and prints what an eager query prints
//! when the plan stays eager, the text table stays eager, a streamed local query prints
//! what an eager one prints down to the final newline, and a remote query that the server
//! cuts off after its response has started fails instead of looking complete.

use crate::common;
#[cfg(feature = "auth")]
use std::io::{Read, Write};

const SELECT: &str = "SELECT ?s ?o WHERE { ?s <urn:p> ?o } ORDER BY ?s";

#[track_caller]
fn run(args: &[&str]) -> String {
    common::stdout(&common::expect_ok(common::cli().args(args), args))
}

#[test]
fn a_default_local_query_matches_auto_and_rejects_eager() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data.ttl");
    std::fs::write(&data, "<urn:a> <urn:p> 1 .\n<urn:b> <urn:p> 2 .\n").unwrap();
    let db = dir.path().join("db").to_str().unwrap().to_string();
    run(&["load", "--create", "--store", &db, data.to_str().unwrap()]);
    for format in ["json", "tsv", "csv", "xml"] {
        let default = run(&["query", "--store", &db, "--format", format, SELECT]);
        let auto = run(&[
            "query",
            "--store",
            &db,
            "--format",
            format,
            "--execution",
            "auto",
            SELECT,
        ]);
        assert_eq!(default, auto, "{format}");
    }
    // Omitted --execution with explicit --results text renders a padded table; explicit
    // --execution auto or streaming streams TSV.
    let text_default = run(&["query", "--store", &db, "--format", "text", SELECT]);
    assert!(
        text_default.contains('|') && text_default.contains("<urn:a>"),
        "{text_default}"
    );
    let text_auto = run(&[
        "query",
        "--store",
        &db,
        "--format",
        "text",
        "--execution",
        "auto",
        SELECT,
    ]);
    let text_streaming = run(&[
        "query",
        "--store",
        &db,
        "--format",
        "text",
        "--execution",
        "streaming",
        SELECT,
    ]);
    let tsv = run(&["query", "--store", &db, "--format", "tsv", SELECT]);
    assert_eq!(text_auto, tsv);
    assert_eq!(text_streaming, tsv);
    common::expect_exit(
        common::cli().args(["query", "--store", &db, "--execution", "eager", SELECT]),
        2,
        &["query", "--execution", "eager"],
    );
}

#[test]
fn progress_profiles_a_local_query_on_stderr() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data.ttl");
    std::fs::write(&data, "<urn:a> <urn:p> 1 .\n<urn:b> <urn:p> 2 .\n").unwrap();
    let data = data.to_str().unwrap();
    // the filter waits 700 ms for each row, so the query runs over the first report
    let slow = "SELECT ?s { ?s <urn:p> ?o FILTER(<http://jena.apache.org/ARQ/function#wait>(700)) } ORDER BY ?s";
    let args = [
        "query",
        "--input",
        data,
        "--format",
        "csv",
        "--progress",
        slow,
    ];
    let out = common::expect_ok(common::cli().args(args), &args);
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    let plain = ["query", "--input", data, "--format", "csv", slow];
    assert_eq!(common::stdout(&out), run(&plain), "the answer is unchanged");
    assert!(stderr.contains("running 1.0 s · 0 rows"), "{stderr}");
    let table: Vec<&str> = stderr
        .lines()
        .skip_while(|l| !l.starts_with("operator"))
        .collect();
    assert!(table.len() >= 3, "{stderr}");
    // the root returned both rows, and the filter took the time
    assert_eq!(table[1].split_whitespace().nth(1), Some("2"), "{stderr}");
    let hot: Vec<_> = table.iter().filter(|l| l.contains("● #1")).collect();
    assert_eq!(hot.len(), 1, "{stderr}");

    let both = ["query", "--input", data, "--progress", "--explain", SELECT];
    let out = common::cli().args(both).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    let remote = [
        "query",
        "--server",
        "http://127.0.0.1:9",
        "--dataset",
        "ds",
        "--progress",
        SELECT,
    ];
    let out = common::cli().args(remote).output().unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("--progress requires a local query"),
        "{stderr}"
    );
}

#[test]
fn explain_never_executes_query_or_service() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data.ttl");
    std::fs::write(&data, "<urn:a> <urn:p> 1 .\n").unwrap();
    let db = dir.path().join("db").to_str().unwrap().to_string();
    run(&["load", "--create", "--store", &db, data.to_str().unwrap()]);
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let select_svc = format!(
        "SELECT ?s WHERE {{ SERVICE <http://127.0.0.1:{port}/sparql> {{ ?s <urn:p> ?o }} }}"
    );
    let ask_svc = format!("ASK {{ SERVICE <http://127.0.0.1:{port}/sparql> {{ ?s <urn:p> ?o }} }}");
    for args in [
        vec!["query", "--store", &db, "--explain", &select_svc],
        vec![
            "query",
            "--store",
            &db,
            "--explain",
            "--plan-format",
            "text",
            &select_svc,
        ],
        vec![
            "query",
            "--store",
            &db,
            "--explain",
            "--plan-format",
            "json",
            &select_svc,
        ],
        vec![
            "query",
            "--store",
            &db,
            "--explain",
            "--format",
            "json",
            &select_svc,
        ],
        vec![
            "query",
            "--store",
            &db,
            "--execution",
            "auto",
            "--explain",
            "--plan-format",
            "json",
            &select_svc,
        ],
        vec![
            "query",
            "--store",
            &db,
            "--explain",
            "--plan-format",
            "json",
            &ask_svc,
        ],
    ] {
        let out = run(&args);
        assert!(!out.is_empty(), "{args:?}");
        if args.contains(&"json") {
            let v: serde_json::Value = serde_json::from_str(&out).unwrap();
            assert_eq!(v["type"], "plan", "{args:?}: {out}");
            assert!(v["plan"].is_object(), "{args:?}: {out}");
        }
    }
    assert!(
        matches!(listener.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock),
        "--explain must never connect to a SERVICE endpoint"
    );
}

#[test]
fn a_streamed_local_query_matches_auto() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data.ttl");
    std::fs::write(&data, "<urn:a> <urn:p> 1 .\n<urn:b> <urn:p> 2 .\n").unwrap();
    let db = dir.path().join("db").to_str().unwrap().to_string();
    run(&["load", "--create", "--store", &db, data.to_str().unwrap()]);
    for query in [SELECT, "ASK { ?s <urn:p> ?o }"] {
        for format in ["json", "tsv", "csv", "xml"] {
            let output = |execution: &str| {
                run(&[
                    "query",
                    "--store",
                    &db,
                    "--format",
                    format,
                    "--execution",
                    execution,
                    query,
                ])
            };
            assert_eq!(output("streaming"), output("auto"), "{format} {query}");
        }
    }
}

// a remote query needs the client that the auth feature brings in; without it the command
// refuses at once and the stub server below would wait for a connection that never comes
#[cfg(feature = "auth")]
#[test]
fn a_remote_answer_cut_off_after_it_started_fails_the_command() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        let mut request = Vec::new();
        let mut buf = [0u8; 4096];
        while !request.windows(4).any(|w| w == b"\r\n\r\n") {
            let n = socket.read(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            request.extend_from_slice(&buf[..n]);
        }
        let body = "?s\t?o\n<urn:a>\t1\n";
        let response = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/tab-separated-values\r\n\
             transfer-encoding: chunked\r\n\r\n{:x}\r\n{body}\r\n",
            body.len()
        );
        socket.write_all(response.as_bytes()).unwrap();
        socket.flush().unwrap();
        // the connection closes without the terminating chunk
        String::from_utf8_lossy(&request).into_owned()
    });
    let o = common::cli()
        .args([
            "query",
            "--server",
            &format!("http://127.0.0.1:{port}"),
            "--dataset",
            "ds",
            "--format",
            "tsv",
            SELECT,
        ])
        .output()
        .unwrap();
    let request = server.join().unwrap();
    assert!(
        !o.status.success(),
        "a truncated answer exited successfully\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    // without --execution the server's default applies
    assert!(!request.contains("execution="), "{request}");
}

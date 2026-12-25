//! Real CLI imports: mode overrides, native xz detection and ordered JSON-LD.
use sparkles::codec::Codec;
use std::io::Write;
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_sparkles");

#[test]
fn cli_load_modes_and_jsonld_profile() {
    let dir = tempfile::tempdir().unwrap();
    let mut compressed = Vec::new();
    let mut writer = Codec::Xz.writer(&mut compressed, None, 1).unwrap();
    writer
        .write_all(b"@prefix ex: <urn:> . ex:s ex:p ex:o .")
        .unwrap();
    writer.finish().unwrap();
    std::fs::write(dir.path().join("data.ttl.xz"), compressed).unwrap();
    for mode in ["auto", "streaming", "buffered"] {
        let out = Command::new(BIN)
            .current_dir(dir.path())
            .args([
                "load",
                "--create",
                "--loc",
                mode,
                "--parse-mode",
                mode,
                "--auto-buffer-bytes",
                "1024",
                "data.ttl.xz",
            ])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let store =
            sparkles::store::Store::open(&dir.path().join(mode), Default::default()).unwrap();
        assert_eq!(store.snapshot().len(), 1);
    }
    std::fs::write(
        dir.path().join("late.jsonld"),
        r#"{"@id":"urn:s","p":"value","@context":{"p":"urn:p"}}"#,
    )
    .unwrap();
    let out = Command::new(BIN)
        .current_dir(dir.path())
        .args([
            "load",
            "--create",
            "--loc",
            "json",
            "--parse-mode",
            "streaming",
            "--jsonld-streaming",
            "late.jsonld",
        ])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let store = sparkles::store::Store::open(&dir.path().join("json"), Default::default()).unwrap();
    assert_eq!(store.snapshot().len(), 0);
}

use super::cli_update_support::expect;
use std::process::{Output, Stdio};

fn pipe(dir: &std::path::Path, args: &[&str], bytes: &[u8]) -> Output {
    let mut child = Command::new(BIN)
        .current_dir(dir)
        .env_remove("SPARKLES_SERVER")
        .env_remove("SPARKLES_TOKEN")
        .env("XDG_CONFIG_HOME", dir.join("config"))
        .env("NO_PROXY", "*")
        .env("TMPDIR", dir)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let _ = child.stdin.take().unwrap().write_all(bytes);
    child.wait_with_output().unwrap()
}

fn compressed(codec: Codec, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut w = codec.writer(&mut out, None, 1).unwrap();
    w.write_all(data).unwrap();
    w.finish().unwrap();
    out
}

const NT: &[u8] = b"<urn:s> <urn:p> <urn:o> .\n";

#[test]
fn stdin_needs_a_syntax_and_checked_input_has_a_hard_staging_limit() {
    let d = tempfile::tempdir().unwrap();
    let run = |flags: &[&str]| {
        pipe(
            d.path(),
            &[&["load", "--loc", "db", "--create"][..], flags].concat(),
            NT,
        )
    };
    for (args, marker) in [
        (&["-"][..], "--format"),
        (&["--format", "bogus", "-"], "unknown RDF syntax"),
        (
            &["--format", "nt", "--parse-mode", "buffered", "-"],
            "buffered",
        ),
        (
            &["--format", "nt", "--check", "--max-stage-bytes", "2", "-"],
            "--max-stage-bytes",
        ),
        (&["--format", "nt", "-", "-"], "stdin can only be read once"),
    ] {
        let out = run(args);
        assert!(expect(&out, 1).contains(marker), "{out:?}");
        assert!(!d.path().join("db").exists());
        assert!(out.stdout.is_empty());
    }
    let out = run(&[
        "--format",
        "nt",
        "--check",
        "--max-stage-bytes",
        &NT.len().to_string(),
        "-",
    ]);
    expect(&out, 0);
}

#[test]
fn mixed_local_files_and_compressed_stdin_commit_once_or_roll_back() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("data.ttl"), "<urn:f> <urn:p> 1 .").unwrap();
    let load = |data: &[u8]| {
        pipe(
            d.path(),
            &[
                "load",
                "--create",
                "--loc",
                "db",
                "--receipt",
                "json",
                "--format",
                "application/n-quads",
                "data.ttl",
                "-",
            ],
            &compressed(Codec::Xz, data),
        )
    };
    let quads = b"<urn:s> <urn:p> <urn:o> <urn:g> .\n";
    let out = load(&[quads.as_slice(), b"broken"].concat());
    expect(&out, 1);
    assert!(out.stdout.is_empty());
    let count = || {
        sparkles::store::Store::open(&d.path().join("db"), Default::default())
            .unwrap()
            .snapshot()
            .len()
    };
    assert_eq!(count(), 0);
    let out = load(quads);
    expect(&out, 0);
    assert_eq!(count(), 2);
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["receipt"]["commit"]["seq"], 1);
}

#[cfg(feature = "auth")]
#[test]
fn remote_stdin_retry_is_explicit_and_never_follows_a_redirect() {
    use super::cli_update_support::HttpProbe;
    let d = tempfile::tempdir().unwrap();
    const REFUSAL: &str = r#"{"writeOutcome":"not-committed","retryable":true}"#;
    const RECEIPT: &str = r#"{"dataset":"ds","datasetId":"12345678-1234-1234-1234-123456789012","committed":true,"commit":{"seq":7,"ref":"commit:7","kind":"upload","generation":"gen-1","bulk":false}}"#;
    for (status, replay, attempts) in [
        ("503 Busy\r\nRetry-After: 0", false, 1),
        ("503 Busy\r\nRetry-After: 0", true, 2),
        ("307 Redirect\r\nLocation: /ds/data", true, 1),
    ] {
        let probe = HttpProbe::responses(
            move |i| {
                Some(if i == 0 {
                    (status, REFUSAL)
                } else {
                    ("200 OK", RECEIPT)
                })
            },
            "application/json",
        );
        let mut args = vec![
            "load",
            "--server",
            &probe.url,
            "--dataset",
            "ds",
            "--format",
            "nt",
            "--receipt",
            "json",
            "-",
        ];
        if replay {
            args.push("--replay-stdin");
        }
        let bytes = compressed(Codec::Gzip, NT);
        let out = pipe(d.path(), &args, &bytes);
        expect(&out, i32::from(attempts == 1));
        let requests = probe.finish();
        assert_eq!(requests.len(), attempts);
        for request in requests {
            assert_eq!(request.body, bytes);
            assert!(
                request
                    .headers
                    .iter()
                    .any(|h| h == "content-encoding: gzip")
            );
        }
    }
}

#[cfg(feature = "auth")]
#[test]
fn remote_mixed_upload_and_streamed_patches_return_checked_receipts() {
    use crate::common;
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    let (_child, port) = common::ServerProcess::start(
        common::serve()
            .args(["--mem", "ds"])
            .arg("--data")
            .arg(p.join("data")),
        &p.join("server.log"),
    );
    common::wait_ready(port);
    let base = format!("http://127.0.0.1:{port}");
    let run = |command: &str, flags: &[&str], bytes: &[u8]| {
        pipe(
            p,
            &[
                &[
                    command,
                    "--server",
                    &base,
                    "--dataset",
                    "ds",
                    "--receipt",
                    "jsonl",
                ][..],
                flags,
            ]
            .concat(),
            bytes,
        )
    };
    std::fs::write(p.join("data.ttl"), "<urn:f> <urn:p> 1 .").unwrap();
    let load = |data: &[u8]| {
        run(
            "load",
            &["data.ttl", "--format", "nt", "-"],
            &compressed(Codec::Gzip, data),
        )
    };
    let bad = load(b"bad");
    expect(&bad, 1);
    assert!(bad.stdout.is_empty());
    let receipt = |output: Output, code: i32| {
        expect(&output, code);
        let doc: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(doc["version"], 1);
        assert_eq!(doc["branch"], "main");
        assert_eq!(doc["type"], "receipt");
        doc
    };
    let loaded = receipt(load(NT), 0);
    assert_eq!(loaded["receipt"]["commit"]["seq"], 1);
    assert_eq!(loaded["receipt"]["count"], 2);
    let patch = b"TX .\nA <urn:a> <urn:p> <urn:o> .\nTC .\n";
    let applied = receipt(run("patch", &["--format", "text", "-"], patch), 0);
    assert_eq!(applied["receipt"]["commit"]["seq"], 2);
    let aborted = receipt(run("patch", &["--format", "text", "-"], b"TX .\nTA .\n"), 0);
    assert_eq!(aborted["outcome"], "aborted");
    assert_eq!(aborted["receipt"]["commit"]["seq"], 2);
    std::fs::write(
        p.join("one.rdfp.gz"),
        compressed(Codec::Gzip, b"D <urn:a> <urn:p> <urn:o> .\n"),
    )
    .unwrap();
    let partial = receipt(run("patch", &["one.rdfp.gz", "-"], b"invalid"), 4);
    assert_eq!(partial["receipt"]["commit"]["seq"], 3);
}

#[cfg(feature = "auth")]
#[test]
fn staging_limits_stop_remote_inputs_before_http_and_remove_temporary_files() {
    use super::cli_update_support::HttpProbe;
    for (command, flags, data) in [
        (
            "load",
            &["--format", "nt", "--replay-stdin"][..],
            NT.to_vec(),
        ),
        ("load", &["--format", "nt"][..], compressed(Codec::Xz, NT)),
        (
            "patch",
            &["--format", "text", "--replay-stdin"][..],
            NT.to_vec(),
        ),
        (
            "patch",
            &["--format", "text"][..],
            compressed(Codec::Gzip, NT),
        ),
    ] {
        let d = tempfile::tempdir().unwrap();
        let probe = HttpProbe::new(None);
        let args = [
            &[
                command,
                "--server",
                &probe.url,
                "--dataset",
                "ds",
                "--max-stage-bytes",
                "8",
                "-",
            ][..],
            flags,
        ]
        .concat();
        let out = pipe(d.path(), &args, &data);
        let message = expect(&out, 1);
        assert!(
            message.contains("staging limit") || message.contains("max-stage-bytes"),
            "{message}"
        );
        assert!(out.stdout.is_empty());
        assert!(probe.finish().is_empty());
        assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 0);
    }
}

#[cfg(all(feature = "auth", unix))]
#[tokio::test]
async fn remote_input_streams_before_eof_and_stops_on_cancellation_or_refusal() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::time::{Duration, timeout};
    let d = tempfile::tempdir().unwrap();
    for command in ["load", "patch"] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let format = if command == "load" { "nt" } else { "text" };
        let mut child = tokio::process::Command::new(BIN)
            .args([
                command,
                "--server",
                &url,
                "--dataset",
                "ds",
                "--format",
                format,
                "-",
            ])
            .env("XDG_CONFIG_HOME", d.path())
            .env_remove("SPARKLES_TOKEN")
            .env("NO_PROXY", "*")
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stderr(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        input.write_all(NT).await.unwrap();
        timeout(Duration::from_secs(10), async {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut received = Vec::new();
            while !received.windows(5).any(|w| w == b"urn:o") {
                assert_ne!(socket.read_buf(&mut received).await.unwrap(), 0);
            }
            if command == "load" {
                let status = Command::new("kill")
                    .args(["-INT", &child.id().unwrap().to_string()])
                    .status()
                    .unwrap();
                assert!(status.success());
            } else {
                socket
                    .write_all(
                        b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .await
                    .unwrap();
            }
            let out = child.wait_with_output().await.unwrap();
            let msg = expect(&out, 1);
            assert!(
                msg.contains(if command == "load" {
                    "cancelled"
                } else {
                    "403"
                }),
                "{msg}"
            );
            assert!(out.stdout.is_empty());
        })
        .await
        .expect("the CLI must stop while the producer still holds stdin open");
        drop(input);
    }
}

#[test]
fn compressed_ofn_check_charges_decoded_bytes_and_reuses_the_staged_document() {
    let d = tempfile::tempdir().unwrap();
    let doc = format!(
        "Ontology(<urn:test> {}Declaration(Class(<urn:C>)))",
        " ".repeat(4096)
    );
    let bytes = compressed(Codec::Gzip, doc.as_bytes());
    assert!(bytes.len() < 128);
    let run = |limit: usize| {
        pipe(
            d.path(),
            &[
                "load",
                "--loc",
                "db",
                "--create",
                "--check",
                "--format",
                "ofn",
                "--max-stage-bytes",
                &limit.to_string(),
                "-",
            ],
            &bytes,
        )
    };
    let out = run(128);
    assert!(expect(&out, 1).contains("--max-stage-bytes"));
    assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 0);
    expect(&run(doc.len()), 0);
}

#[cfg(feature = "auth")]
#[test]
fn compressed_ofn_legacy_preflight_uses_bounded_decoded_stdin() {
    use super::cli_update_support::HttpProbe;
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("data.nt"), NT).unwrap();
    let doc = format!(
        "Ontology(<urn:test> {}Declaration(Class(<urn:C>)))",
        " ".repeat(4096)
    );
    let bytes = compressed(Codec::Gzip, doc.as_bytes());
    for limit in [128, doc.len()] {
        let probe = HttpProbe::responses(
            |i| {
                Some(match i {
                    0 => ("404 Not Found", "{}"),
                    1 => (
                        "200 OK",
                        r#"{"dataset":"ds","datasetId":"12345678-1234-1234-1234-123456789012","committed":true,"commit":{"seq":7,"ref":"commit:7","kind":"upload","generation":"gen-1","bulk":false}}"#,
                    ),
                    _ => (
                        "200 OK",
                        r#"{"dataset":"ds","datasetId":"12345678-1234-1234-1234-123456789012","committed":true,"commit":{"seq":8,"ref":"commit:8","kind":"upload","generation":"gen-2","bulk":false}}"#,
                    ),
                })
            },
            "application/json",
        );
        let out = pipe(
            d.path(),
            &[
                "load",
                "--server",
                &probe.url,
                "--dataset",
                "ds",
                "--format",
                "ofn",
                "--max-stage-bytes",
                &limit.to_string(),
                "data.nt",
                "-",
            ],
            &bytes,
        );
        let requests = probe.finish();
        if limit < doc.len() {
            assert!(expect(&out, 1).contains("--max-stage-bytes"));
            assert!(requests.is_empty());
        } else {
            expect(&out, 0);
            assert_eq!(requests.len(), 3);
            assert_eq!(requests[2].body, doc.as_bytes());
            assert!(
                !requests[2]
                    .headers
                    .iter()
                    .any(|h| h.starts_with("content-encoding:"))
            );
        }
    }
}

#[cfg(all(feature = "auth", unix))]
#[tokio::test]
async fn interrupt_between_patches_preserves_the_first_commit() {
    use super::cli_update_support::HttpProbe;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::time::{Duration, timeout};
    let d = tempfile::tempdir().unwrap();
    std::fs::write(
        d.path().join("first.rdfp"),
        b"A <urn:s> <urn:p> <urn:o> .\n",
    )
    .unwrap();
    let gzip = compressed(Codec::Gzip, NT);
    for prefix in [&[][..], &gzip[..Codec::MAGIC_LEN]] {
        let staging = tempfile::tempdir().unwrap();
        let probe = HttpProbe::new(Some((
            "200 OK",
            r#"{"dataset":"ds","datasetId":"12345678-1234-1234-1234-123456789012","committed":true,"commit":{"seq":7,"ref":"commit:7","kind":"patch","generation":"gen-1","bulk":false},"aborted":false,"inserted":1,"deleted":0}"#,
        )));
        let mut child = tokio::process::Command::new(BIN)
            .current_dir(d.path())
            .args([
                "patch",
                "--server",
                &probe.url,
                "--dataset",
                "ds",
                "--receipt",
                "jsonl",
                "first.rdfp",
                "-",
            ])
            .env("XDG_CONFIG_HOME", d.path())
            .env("TMPDIR", staging.path())
            .env_remove("SPARKLES_TOKEN")
            .env("NO_PROXY", "*")
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stderr(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        input.write_all(prefix).await.unwrap();
        let mut records = BufReader::new(child.stdout.take().unwrap()).lines();
        let line = timeout(Duration::from_secs(5), records.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let receipt: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(receipt["outcome"], "committed");
        if !prefix.is_empty() {
            // Interrupt the decoder only after it has opened its output file.
            timeout(Duration::from_secs(5), async {
                loop {
                    let mut files = tokio::fs::read_dir(staging.path()).await.unwrap();
                    if files.next_entry().await.unwrap().is_some() {
                        break;
                    }
                }
            })
            .await
            .expect("compressed input must reach staging");
        }
        assert!(
            Command::new("kill")
                .args(["-INT", &child.id().unwrap().to_string()])
                .status()
                .unwrap()
                .success()
        );
        let out = timeout(Duration::from_secs(5), child.wait_with_output())
            .await
            .expect("SIGINT must interrupt stdin without EOF")
            .unwrap();
        assert!(expect(&out, 4).contains("partial patch application after 1 commit"));
        assert!(records.next_line().await.unwrap().is_none());
        assert_eq!(probe.finish().len(), 1);
        assert_eq!(std::fs::read_dir(staging.path()).unwrap().count(), 0);
        drop(input);
    }
}

#[test]
fn load_reports_progress_on_stderr_unless_quiet() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("data.nt"), "<urn:s> <urn:p> <urn:o> .\n").unwrap();
    std::fs::write(dir.path().join("bad.nt"), "<urn:s> <urn:p> .\n").unwrap();
    let load = |args: &[&str]| {
        let out = Command::new(BIN)
            .current_dir(dir.path())
            .env_remove("RUST_LOG")
            // The log lines have colors even on a pipe, and only the progress is checked.
            .env("NO_COLOR", "1")
            .args(["load", "--create"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.stdout.is_empty());
        (out.status, String::from_utf8(out.stderr).unwrap())
    };

    let (status, err) = load(&["--loc", "a", "data.nt"]);
    assert!(status.success(), "{err}");
    assert!(err.contains("  0% parsing\n"), "{err}");
    assert!(err.contains("100% done · 1 quads\n"), "{err}");
    // stderr is a pipe here, so nothing is drawn in place
    assert!(!err.contains('\r'), "{err}");

    // Several files are counted, and a pipe still gets no cursor movements.
    std::fs::write(dir.path().join("more.nt"), "<urn:s> <urn:p> <urn:o2> .\n").unwrap();
    let (status, err) = load(&["--loc", "two", "data.nt", "more.nt"]);
    assert!(status.success(), "{err}");
    assert!(err.contains("  0% parsing · 0 of 2 files\n"), "{err}");
    assert!(err.contains("100% done · 2 quads\n"), "{err}");
    assert!(!err.contains(['\r', '\x1b']), "{err}");
    let (status, err) = load(&["--quiet", "--loc", "silent", "data.nt", "more.nt"]);
    assert!(status.success(), "{err}");
    assert_eq!(err.lines().count(), 1, "{err}");

    for quiet in ["--quiet", "-q"] {
        let (status, err) = load(&[quiet, "--loc", quiet.trim_matches('-'), "data.nt"]);
        assert!(status.success(), "{err}");
        assert!(!err.contains('%'), "{err}");
        // the result of the load is not progress
        assert_eq!(err.lines().count(), 1, "{err}");
        assert!(err.contains("loaded 1 quads"), "{err}");
    }

    let (status, err) = load(&["--loc", "bad", "bad.nt"]);
    assert!(!status.success());
    assert!(!err.contains("100%"), "{err}");
}

/// Ctrl-C and SIGTERM end the line that the bar is drawn on, and still stop a load at once.
#[cfg(unix)]
#[test]
fn an_interrupted_load_ends_its_progress_line() {
    for signal in [libc::SIGINT, libc::SIGTERM] {
        let shown = interrupted_load(signal, false);
        // The terminal turns the newline into a carriage return and a newline.
        assert!(shown.ends_with("\r\n"), "{shown:?}");
        assert_eq!(shown.matches('\n').count(), 1, "{shown:?}");
    }
}

/// A terminal that takes no output, as after Ctrl-S, does not keep the load running.
#[cfg(unix)]
#[test]
fn an_interrupted_load_stops_while_its_terminal_is_suspended() {
    for signal in [libc::SIGINT, libc::SIGTERM] {
        let shown = interrupted_load(signal, true);
        assert!(!shown.contains('\n'), "{shown:?}");
    }
}

/// Send `signal` to a load that has drawn its bar on a terminal and waits for more input,
/// check that the signal stops it, and return what the terminal showed.
#[cfg(unix)]
fn interrupted_load(signal: libc::c_int, suspended: bool) -> String {
    use std::io::Read;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::process::ExitStatusExt;
    use std::sync::Mutex;
    use std::sync::mpsc::channel;
    use std::time::Duration;

    /// Held from `ptsname`, whose answer is in storage that all its callers share, until
    /// the name has been used.
    static PTSNAME: Mutex<()> = Mutex::new(());

    // A terminal for stderr.
    let names = PTSNAME.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: the calls take a descriptor that this test owns. Only this function calls
    // `ptsname` in this test process, and the lock keeps another thread from replacing
    // `name` before it is opened.
    let (terminal, slave) = unsafe {
        let fd = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY);
        assert!(fd >= 0, "{}", std::io::Error::last_os_error());
        let terminal = OwnedFd::from_raw_fd(fd);
        assert_eq!(libc::grantpt(terminal.as_raw_fd()), 0);
        assert_eq!(libc::unlockpt(terminal.as_raw_fd()), 0);
        let name = libc::ptsname(terminal.as_raw_fd());
        assert!(!name.is_null());
        let slave = libc::open(name, libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC);
        assert!(slave >= 0, "{}", std::io::Error::last_os_error());
        (terminal, OwnedFd::from_raw_fd(slave))
    };
    drop(names);

    struct Running(std::process::Child);
    impl Drop for Running {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let control = slave.try_clone().unwrap();
    let mut child = Running(
        Command::new(BIN)
            .current_dir(dir.path())
            .env_remove("RUST_LOG")
            .args(["load", "--create", "--loc", "db", "--format", "nt", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(slave)
            .spawn()
            .unwrap(),
    );
    // The input stays open, so the load waits for more of it.
    let mut input = child.0.stdin.take().unwrap();
    input.write_all(b"<urn:s> <urn:p> <urn:o> .\n").unwrap();
    input.flush().unwrap();

    let (send, shown) = channel();
    let reader = std::thread::spawn(move || {
        let mut terminal = std::fs::File::from(terminal);
        let mut all = Vec::new();
        let mut buf = [0; 1024];
        // Linux answers EIO once the other end is closed.
        while let Ok(n) = terminal.read(&mut buf) {
            if n == 0 {
                break;
            }
            all.extend_from_slice(&buf[..n]);
            if all.contains(&b'[') {
                let _ = send.send(());
            }
        }
        String::from_utf8_lossy(&all).into_owned()
    });
    shown
        .recv_timeout(Duration::from_secs(30))
        .expect("the bar is drawn before the input ends");
    // The bar is written in one piece or a few. Let the rest arrive.
    std::thread::sleep(Duration::from_millis(200));
    if suspended {
        // SAFETY: the descriptor is open.
        let stopped = unsafe { libc::tcflow(control.as_raw_fd(), libc::TCOOFF) };
        assert_eq!(stopped, 0, "{}", std::io::Error::last_os_error());
    }
    // SAFETY: this signals only the child that this test owns, which has not been reaped.
    let sent = unsafe { libc::kill(child.0.id() as libc::pid_t, signal) };
    assert_eq!(sent, 0, "{}", std::io::Error::last_os_error());
    let start = std::time::Instant::now();
    let status = loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            break status;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "still running");
        std::thread::sleep(Duration::from_millis(10));
    };
    // The reader ends once nothing holds the other end of the terminal.
    drop(control);
    let shown = reader.join().unwrap();
    assert_eq!(status.signal(), Some(signal), "{shown:?}");
    assert!(shown.contains("] parsing"), "{shown:?}");
    drop(input);
    shown
}

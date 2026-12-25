//! `sparkles running` and `sparkles tasks`: the requests they send, what they print and
//! their exit status, against a scripted server, and once against a real one.

use crate::common;

use serde_json::{Value as J, json};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::process::Output;
use std::sync::{Arc, Mutex};

/// A server that answers each request with `answer(method, path, n)`, where `n` counts
/// the requests before it, and keeps their request lines and tokens.
struct Scripted {
    port: u16,
    seen: Arc<Mutex<Vec<String>>>,
}

impl Scripted {
    fn start(answer: impl Fn(&str, &str, usize) -> (u16, J) + Send + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen: Arc<Mutex<Vec<String>>> = Arc::default();
        let log = seen.clone();
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
                let Some(Ok(request)) = lines.next() else {
                    continue;
                };
                let mut token = String::new();
                for line in lines.map_while(Result::ok) {
                    if line.is_empty() {
                        break;
                    }
                    if let Some((name, value)) = line.split_once(": ")
                        && name.eq_ignore_ascii_case("authorization")
                    {
                        token = format!(" {value}");
                    }
                }
                let mut words = request.split(' ');
                let method = words.next().unwrap_or("");
                let path = words.next().unwrap_or("");
                let n = {
                    let mut log = log.lock().unwrap();
                    log.push(format!("{method} {path}{token}"));
                    log.len() - 1
                };
                let (status, body) = answer(method, path, n);
                let body = body.to_string();
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        Self { port, seen }
    }

    fn run(&self, args: &[&str]) -> Output {
        run(self.port, args)
    }

    fn seen(&self) -> Vec<String> {
        std::mem::take(&mut *self.seen.lock().unwrap())
    }
}

/// The server comes from the environment, as `--server` would give it.
fn run(port: u16, args: &[&str]) -> Output {
    let dir = tempfile::tempdir().unwrap();
    common::cli_isolated_in(dir.path())
        .args(args)
        .env("SPARKLES_SERVER", format!("http://127.0.0.1:{port}"))
        .env_remove("SPARKLES_TOKEN")
        .output()
        .unwrap()
}

fn running() -> J {
    json!([{
        "registration": "9:q-1", "id": "q-1", "dataset": "wiki", "branch": "main",
        "principal": "user:bob", "startedAt": "2026-01-01T00:00:00Z", "elapsedMs": 1250,
        "timeoutMs": 30000, "state": "running", "phase": "aggregating",
        "rowsEmitted": 42, "memoryBytes": 2048, "memoryLimitBytes": 1 << 20,
    }])
}

fn task(state: &str) -> J {
    json!({
        "id": "7", "kind": "backup", "dataset": "wiki", "state": state,
        "startedAt": "2026-01-01T00:00:00Z", "progress": 0.5,
        "message": "writing N-Quads", "cancellable": state == "running",
    })
}

#[test]
fn running_lists_queries_with_their_progress() {
    let s = Scripted::start(|_, _, _| (200, running()));
    let args = ["running", "--dataset", "/wiki"];
    let out = s.run(&args);
    common::assert_exit_code(&out, 0, &args);
    let text = common::stdout(&out);
    for cell in [
        "q-1",
        "user:bob",
        "1.2 s / 30.0 s",
        "aggregating",
        "42",
        "2.0 KiB / 1.0 MiB",
    ] {
        assert!(text.contains(cell), "{cell} in {text}");
    }
    let args = ["running", "list", "--format", "json"];
    let out = s.run(&args);
    common::assert_exit_code(&out, 0, &args);
    let list: J = serde_json::from_str(&common::stdout(&out)).unwrap();
    assert_eq!(list, running());
    assert_eq!(s.seen(), ["GET /$/running?dataset=wiki", "GET /$/running"]);
}

#[test]
fn the_token_reaches_the_server() {
    let s = Scripted::start(|_, _, _| (200, json!([])));
    let dir = tempfile::tempdir().unwrap();
    let url = format!("http://127.0.0.1:{}", s.port);
    let out = common::cli_isolated_in(dir.path())
        .args(["running", "--server", &url])
        .env("SPARKLES_TOKEN", "t0ken")
        .env_remove("SPARKLES_SERVER")
        .output()
        .unwrap();
    common::assert_exit_code(&out, 0, &["running"]);
    assert_eq!(common::stdout(&out), "no running queries\n");
    assert_eq!(s.seen(), ["GET /$/running Bearer t0ken"]);
}

#[test]
fn running_cancel_selects_a_registration_and_reports_refusals() {
    let s = Scripted::start(|_, path, _| {
        if path.contains("gone") {
            (404, json!({ "error": "no such running query" }))
        } else if path.contains("registration=") {
            (202, running()[0].clone())
        } else {
            (
                409,
                json!({ "error": "several active queries use this id, specify registration" }),
            )
        }
    });
    let args = [
        "running",
        "cancel",
        "q-1",
        "--registration",
        "9:q-1",
        "--principal",
        "user:bob",
    ];
    let out = s.run(&args);
    common::assert_exit_code(&out, 0, &args);
    assert_eq!(common::stdout(&out), "cancelling query q-1\n");
    let out = s.run(&[&args[..], &["--format", "json"]].concat());
    let cancelled: J = serde_json::from_str(&common::stdout(&out)).unwrap();
    assert_eq!(cancelled["id"], "q-1");
    let wanted = "DELETE /$/running/q-1?registration=9%3Aq-1&principal=user%3Abob";
    assert_eq!(s.seen(), [wanted, wanted]);

    let out = s.run(&["running", "cancel", "q-1"]);
    common::assert_exit_code(&out, 1, &["ambiguous"]);
    assert!(common::stderr(&out).contains("--registration"));
    let out = s.run(&["running", "cancel", "gone"]);
    common::assert_exit_code(&out, 1, &["gone"]);
    assert!(common::stderr(&out).contains("no running query \"gone\""));
}

#[test]
fn tasks_filters_by_dataset_and_activity() {
    let s = Scripted::start(|_, _, _| {
        let mut done = task("done");
        done["id"] = "8".into();
        let mut other = task("running");
        other["id"] = "9".into();
        other["dataset"] = "other".into();
        (200, json!([task("running"), done, other]))
    });
    let ids = |args: &[&str]| -> Vec<String> {
        let args = [args, &["--format", "json"]].concat();
        let out = s.run(&args);
        common::assert_exit_code(&out, 0, &args);
        let list: Vec<J> = serde_json::from_str(&common::stdout(&out)).unwrap();
        list.iter()
            .map(|t| t["id"].as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(ids(&["tasks"]), ["7", "8", "9"]);
    assert_eq!(ids(&["tasks", "list", "--active"]), ["7", "9"]);
    assert_eq!(ids(&["tasks", "--active", "--dataset", "wiki"]), ["7"]);
    let out = s.run(&["tasks", "--dataset", "wiki"]);
    let text = common::stdout(&out);
    assert_eq!(text.lines().count(), 3, "{text}");
    assert!(text.contains("writing N-Quads  50%"), "{text}");
}

/// Without a terminal the progress line is never drawn, so stderr carries only errors.
#[test]
fn tasks_show_watches_until_the_task_ends() {
    let s = Scripted::start(|_, _, n| (200, task(if n < 2 { "running" } else { "done" })));
    let args = ["tasks", "show", "7", "--watch", "--interval", "0.1"];
    let out = s.run(&args);
    common::assert_exit_code(&out, 0, &args);
    assert_eq!(s.seen(), ["GET /$/tasks/7"; 3]);
    assert!(common::stdout(&out).contains("state        done\n"));
    assert_eq!(common::stderr(&out), "");

    let s = Scripted::start(|_, _, n| (200, task(if n == 0 { "running" } else { "failed" })));
    let args = [
        "tasks",
        "show",
        "7",
        "--watch",
        "--interval",
        "0.1",
        "-q",
        "--format",
        "json",
    ];
    let out = s.run(&args);
    common::assert_exit_code(&out, 1, &args);
    let ended: J = serde_json::from_str(&common::stdout(&out)).unwrap();
    assert_eq!(ended["state"], "failed");
    assert!(common::stderr(&out).contains("task 7 failed"));
    // reading a failed task is no failure of the command
    let args = ["tasks", "show", "7"];
    common::assert_exit_code(&s.run(&args), 0, &args);
}

#[test]
fn tasks_cancel_reports_what_the_server_decided() {
    let s = Scripted::start(|method, path, _| {
        assert_eq!(method, "DELETE");
        match path {
            "/$/tasks/7" => (202, task("running")),
            "/$/tasks/8" => (
                409,
                json!({ "error": "task 8 has finished", "code": "not-cancellable" }),
            ),
            "/$/tasks/9" => (403, json!({ "error": "admin access to /wiki required" })),
            _ => (404, json!({ "error": "no such task" })),
        }
    });
    let out = s.run(&["tasks", "cancel", "7"]);
    common::assert_exit_code(&out, 0, &["7"]);
    assert_eq!(common::stdout(&out), "cancelling task 7\n");
    for (id, wanted) in [
        ("8", "task 8 has finished (409)"),
        ("9", "admin access to /wiki required (403)"),
        ("a/b", "no task \"a/b\""),
    ] {
        let out = s.run(&["tasks", "cancel", id]);
        common::assert_exit_code(&out, 1, &[id]);
        assert_eq!(common::stdout(&out), "");
        assert!(
            common::stderr(&out).contains(wanted),
            "{}",
            common::stderr(&out)
        );
    }
    assert_eq!(s.seen().last().unwrap(), "DELETE /$/tasks/a%2Fb");
}

/// The members that the commands read are the ones that the server writes.
#[test]
fn both_commands_read_a_real_server() {
    let dir = tempfile::tempdir().unwrap();
    let (_child, port) = common::ServerProcess::start(
        common::serve().args(["--mem", "demo"]),
        &dir.path().join("server.log"),
    );
    common::wait_ready(port);
    let out = run(port, &["running"]);
    common::assert_exit_code(&out, 0, &["running"]);
    assert_eq!(common::stdout(&out), "no running queries\n");
    let out = run(port, &["tasks", "--dataset", "absent"]);
    common::assert_exit_code(&out, 0, &["tasks"]);
    assert_eq!(common::stdout(&out), "no tasks\n");
    for args in [
        ["running", "cancel", "absent"],
        ["tasks", "cancel", "absent"],
        ["tasks", "show", "absent"],
    ] {
        let out = run(port, &args);
        common::assert_exit_code(&out, 1, &args);
        assert!(
            common::stderr(&out).contains("\"absent\""),
            "{}",
            common::stderr(&out)
        );
    }
}

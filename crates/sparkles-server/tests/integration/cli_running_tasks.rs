//! `sparkles running` and `sparkles tasks`: the requests they send, what they print and
//! their exit status, against a scripted server, and once against a real one.

use crate::common;

use serde_json::{Value as J, json};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

/// A server that answers each request with `answer(method, path, n)`, where `n` counts
/// the requests before it, and keeps their request lines and tokens. Its thread ends with
/// it.
struct Scripted {
    port: u16,
    seen: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    listener: Option<JoinHandle<()>>,
}

impl Drop for Scripted {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        // The connection wakes the thread out of `accept`. Without one it could wait
        // for ever, so the join depends on it.
        let woken = TcpStream::connect(("127.0.0.1", self.port));
        let listener = self.listener.take().expect("joined once");
        if woken.is_err() && !listener.is_finished() {
            return;
        }
        // A failed assertion in `answer` fails the test, unless it is failing already.
        if let Err(panic) = listener.join()
            && !std::thread::panicking()
        {
            std::panic::resume_unwind(panic);
        }
    }
}

impl Scripted {
    fn start(answer: impl Fn(&str, &str, usize) -> (u16, J) + Send + 'static) -> Self {
        Self::start_text(move |method, path, n| {
            let (status, body) = answer(method, path, n);
            (status, body.to_string())
        })
    }

    fn start_text(answer: impl Fn(&str, &str, usize) -> (u16, String) + Send + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen: Arc<Mutex<Vec<String>>> = Arc::default();
        let log = seen.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let listener = std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                if stopped.load(Ordering::Acquire) {
                    break;
                }
                // A client that connects and sends nothing must not hold up the drop.
                let limit = Some(Duration::from_secs(5));
                let _ = stream.set_read_timeout(limit);
                let _ = stream.set_write_timeout(limit);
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
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        Self {
            port,
            seen,
            stop,
            listener: Some(listener),
        }
    }

    fn run(&self, args: &[&str]) -> Output {
        run(self.port, args)
    }

    fn seen(&self) -> Vec<String> {
        std::mem::take(&mut *self.seen.lock().unwrap())
    }
}

/// The server comes from the environment, as `--server` would give it.
fn command(dir: &Path, port: u16, args: &[&str]) -> Command {
    let mut cmd = common::cli_isolated_in(dir);
    cmd.args(args)
        .env("SPARKLES_SERVER", format!("http://127.0.0.1:{port}"))
        .env_remove("SPARKLES_TOKEN");
    cmd
}

fn run(port: u16, args: &[&str]) -> Output {
    let dir = tempfile::tempdir().unwrap();
    command(dir.path(), port, args).output().unwrap()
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
    let args = ["server", "queries", "list", "--dataset", "/wiki"];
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
    let args = ["server", "queries", "list", "--format", "json"];
    let out = s.run(&args);
    common::assert_exit_code(&out, 0, &args);
    let list: J = serde_json::from_str(&common::stdout(&out)).unwrap();
    assert_eq!(list, running());
    assert_eq!(
        s.seen(),
        [
            "GET /api/v1/server/queries?dataset=wiki",
            "GET /api/v1/server/queries"
        ]
    );
}

#[test]
fn the_token_reaches_the_server() {
    let s = Scripted::start(|_, _, _| (200, json!([])));
    let dir = tempfile::tempdir().unwrap();
    let url = format!("http://127.0.0.1:{}", s.port);
    let out = common::cli_isolated_in(dir.path())
        .args(["server", "queries", "list", "--server", &url])
        .env("SPARKLES_TOKEN", "t0ken")
        .env_remove("SPARKLES_SERVER")
        .output()
        .unwrap();
    common::assert_exit_code(&out, 0, &["server", "queries", "list"]);
    assert_eq!(common::stdout(&out), "no running queries\n");
    assert_eq!(s.seen(), ["GET /api/v1/server/queries Bearer t0ken"]);
}

#[test]
fn running_cancel_selects_a_registration_and_reports_refusals() {
    let s = Scripted::start(|_, path, _| {
        if path.contains("gone") {
            (404, json!({ "error": "no such running query" }))
        } else if path.contains("registration=") {
            let mut query = running()[0].clone();
            query["state"] = "cancelling".into();
            (202, query)
        } else {
            (
                409,
                json!({ "error": "several active queries use this id, specify registration" }),
            )
        }
    });
    let args = [
        "server",
        "queries",
        "cancel",
        "--yes",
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
    let wanted = "DELETE /api/v1/server/queries/q-1?registration=9%3Aq-1&principal=user%3Abob";
    assert_eq!(s.seen(), [wanted, wanted]);

    let out = s.run(&["server", "queries", "cancel", "--yes", "q-1"]);
    common::assert_exit_code(&out, 1, &["ambiguous"]);
    assert!(common::stderr(&out).contains("--registration"));
    let out = s.run(&["server", "queries", "cancel", "--yes", "gone"]);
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
    assert_eq!(ids(&["server", "tasks", "list"]), ["7", "8", "9"]);
    assert_eq!(ids(&["server", "tasks", "list", "--active"]), ["7", "9"]);
    assert_eq!(
        ids(&["server", "tasks", "list", "--active", "--dataset", "wiki"]),
        ["7"]
    );
    let out = s.run(&["server", "tasks", "list", "--dataset", "wiki"]);
    let text = common::stdout(&out);
    assert_eq!(text.lines().count(), 3, "{text}");
    assert!(text.contains("writing N-Quads  50%"), "{text}");
}

/// Without a terminal the progress line is never drawn, so stderr carries only errors.
#[test]
fn tasks_show_watches_until_the_task_ends() {
    let s = Scripted::start(|_, _, n| (200, task(if n < 2 { "running" } else { "done" })));
    let args = [
        "server",
        "tasks",
        "show",
        "7",
        "--watch",
        "--interval",
        "0.1",
    ];
    let out = s.run(&args);
    common::assert_exit_code(&out, 0, &args);
    assert_eq!(s.seen(), ["GET /api/v1/server/tasks/7"; 3]);
    assert!(common::stdout(&out).contains("state        done\n"));
    assert_eq!(common::stderr(&out), "");

    let s = Scripted::start(|_, _, n| (200, task(if n == 0 { "running" } else { "failed" })));
    let args = [
        "server",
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
    let args = ["server", "tasks", "show", "7"];
    common::assert_exit_code(&s.run(&args), 0, &args);
}

#[test]
fn tasks_cancel_reports_what_the_server_decided() {
    let s = Scripted::start(|method, path, _| {
        assert_eq!(method, "POST");
        match path.strip_suffix("/cancel").unwrap() {
            "/api/v1/server/tasks/7" => (202, task("running")),
            "/api/v1/server/tasks/6" => {
                let mut queued = task("cancelled");
                queued["id"] = "6".into();
                (202, queued)
            }
            "/api/v1/server/tasks/8" => (
                409,
                json!({ "error": "task 8 has finished", "code": "not-cancellable" }),
            ),
            "/api/v1/server/tasks/9" => (403, json!({ "error": "admin access to /wiki required" })),
            _ => (404, json!({ "error": "no such task" })),
        }
    });
    let out = s.run(&["server", "tasks", "cancel", "--yes", "7"]);
    common::assert_exit_code(&out, 0, &["7"]);
    assert_eq!(common::stdout(&out), "cancelling task 7\n");
    // a task that still waited for its turn has ended with the answer
    let out = s.run(&["server", "tasks", "cancel", "--yes", "6"]);
    common::assert_exit_code(&out, 0, &["6"]);
    assert_eq!(common::stdout(&out), "cancelled task 6\n");
    for (id, wanted) in [
        ("8", "task 8 has finished (409)"),
        ("9", "admin access to /wiki required (403)"),
        ("a/b", "no task \"a/b\""),
    ] {
        let out = s.run(&["server", "tasks", "cancel", "--yes", id]);
        common::assert_exit_code(&out, 1, &[id]);
        assert_eq!(common::stdout(&out), "");
        assert!(
            common::stderr(&out).contains(wanted),
            "{}",
            common::stderr(&out)
        );
    }
    assert_eq!(
        s.seen().last().unwrap(),
        "POST /api/v1/server/tasks/a%2Fb/cancel"
    );
}

/// A proxy, another server or another task can answer with a success, which is none of the
/// command unless it describes what was asked for.
#[test]
fn a_success_that_does_not_describe_the_request_is_an_error() {
    const HTML: &str = "<html>signed out</html>";
    let show = ["server", "tasks", "show", "7"];
    let watch = ["server", "tasks", "show", "7", "--watch"];
    let stop_task = ["server", "tasks", "cancel", "--yes", "7"];
    let stop_query = ["server", "queries", "cancel", "--yes", "q-1"];
    let cases: &[(&[&str], u16, &str, &str)] = &[
        (&["server", "queries", "list"], 200, HTML, "no JSON array"),
        (
            &["server", "queries", "list"],
            200,
            r#"[{"id":"q-1"}]"#,
            "in entry 1, it has no state",
        ),
        (&["server", "tasks", "list"], 200, "{}", "no JSON array"),
        (
            &["server", "tasks", "list"],
            200,
            r#"[{"state":"running"}]"#,
            "it has no id",
        ),
        (&show, 200, HTML, "no JSON object"),
        (&show, 200, "null", "no JSON object"),
        (
            &show,
            200,
            r#"{"id":"8","state":"done"}"#,
            "its id is \"8\", not \"7\"",
        ),
        (&watch, 200, r#"{"id":"7"}"#, "it has no state"),
        (
            &watch,
            200,
            r#"{"id":"7","state":"odd"}"#,
            "its state is \"odd\"",
        ),
        (&stop_task, 202, HTML, "no JSON object"),
        (
            &stop_task,
            202,
            r#"{"id":"8","state":"running"}"#,
            "its id is \"8\"",
        ),
        (
            &stop_task,
            202,
            r#"{"id":"7","state":"done"}"#,
            "its state is \"done\"",
        ),
        (
            &stop_task,
            200,
            r#"{"id":"7","state":"running"}"#,
            "answered HTTP 200",
        ),
        (&stop_query, 202, HTML, "no JSON object"),
        (
            &stop_query,
            202,
            r#"{"id":"q-1","state":"running"}"#,
            "its state is \"running\"",
        ),
        (
            &stop_query,
            200,
            r#"{"id":"q-1","state":"cancelling"}"#,
            "answered HTTP 200",
        ),
    ];
    for &(args, status, body, wanted) in cases {
        for format in ["table", "json"] {
            let s = Scripted::start_text(move |_, _, _| (status, body.into()));
            let args = [args, &["--format", format]].concat();
            let out = s.run(&args);
            common::assert_exit_code(&out, 1, &args);
            assert_eq!(common::stdout(&out), "", "{args:?} {body}");
            let error = common::stderr(&out);
            let message = if format == "json" {
                let report: serde_json::Value = serde_json::from_str(&error).unwrap();
                assert!(report["code"].is_string() && report["hint"].is_string());
                report["error"].as_str().unwrap().to_owned()
            } else {
                error
            };
            assert!(message.contains(wanted), "{args:?} {body}: {message}");
        }
    }
}

/// What the commands draw on a terminal, which a pseudoterminal stands in for.
#[cfg(any(
    target_os = "linux",
    target_os = "android",
    target_os = "freebsd",
    target_os = "illumos",
    target_vendor = "apple"
))]
mod terminal {
    use super::*;
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    use rustix::process::{Pid, Signal, kill_process};
    use std::fs::File;
    use std::io::{ErrorKind, Read};
    use std::process::{Child, Stdio};
    use std::time::Instant;

    /// Erases the progress line.
    const ERASE: &str = "\r\x1b[2K";

    /// The side of a pseudoterminal that sees what a program writes to it.
    struct Terminal {
        master: File,
        seen: Vec<u8>,
    }

    impl Terminal {
        /// A terminal and the end that a program writes to.
        fn open() -> (Self, File) {
            let (master, slave) = crate::pseudoterminal::open();
            let seen = Vec::new();
            (Self { master, seen }, slave)
        }

        fn text(&self) -> String {
            String::from_utf8_lossy(&self.seen).into_owned()
        }

        /// Read until `done` accepts what the program wrote, or until it closed the
        /// terminal, and return all of it so far.
        fn read_until(&mut self, done: impl Fn(&str) -> bool) -> String {
            let deadline = Instant::now() + Duration::from_secs(30);
            while !done(&self.text()) {
                let left = deadline.saturating_duration_since(Instant::now());
                assert!(!left.is_zero(), "timed out after {:?}", self.text());
                let wait = Timespec::try_from(left).unwrap();
                let mut ready = [PollFd::new(&self.master, PollFlags::IN)];
                if !matches!(poll(&mut ready, Some(&wait)), Ok(1..)) {
                    continue;
                }
                let mut bytes = [0; 1024];
                match self.master.read(&mut bytes) {
                    Ok(0) => break,
                    Ok(n) => self.seen.extend_from_slice(&bytes[..n]),
                    Err(e) if e.kind() == ErrorKind::Interrupted => {}
                    // Linux reports the end of a pseudoterminal so
                    Err(e) if e.raw_os_error() == Some(libc::EIO) => break,
                    Err(e) => panic!("reading the terminal: {e}"),
                }
            }
            self.text()
        }

        fn read_all(&mut self) -> String {
            self.read_until(|_| false)
        }
    }

    /// A child that does not outlive its test.
    struct Running {
        child: Child,
        _dir: tempfile::TempDir,
    }

    impl Drop for Running {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    impl Running {
        /// Run the command with stderr on a terminal, and stdout on it too or on a pipe.
        fn start(port: u16, args: &[&str], stdout_too: bool) -> (Self, Terminal) {
            let dir = tempfile::tempdir().unwrap();
            let (terminal, slave) = Terminal::open();
            let stdout: Stdio = if stdout_too {
                slave.try_clone().unwrap().into()
            } else {
                Stdio::piped()
            };
            // The command drops its ends of the terminal, so only the child keeps any.
            let child = command(dir.path(), port, args)
                .stdin(Stdio::null())
                .stdout(stdout)
                .stderr(slave)
                .spawn()
                .unwrap();
            (Self { child, _dir: dir }, terminal)
        }

        /// The exit status, and what the command wrote to a piped stdout. The terminal has
        /// been read to its end, so the command has ended or is about to.
        fn end(mut self) -> (Option<i32>, String) {
            let mut out = String::new();
            let mut stdout = self.child.stdout.take().expect("a piped stdout");
            stdout.read_to_string(&mut out).unwrap();
            (self.child.wait().unwrap().code(), out)
        }
    }

    const WATCH: [&str; 7] = [
        "server",
        "tasks",
        "show",
        "7",
        "--watch",
        "--interval",
        "0.1",
    ];

    /// A server whose task ends with the third answer.
    fn ending() -> Scripted {
        Scripted::start(|_, _, n| (200, task(if n < 2 { "running" } else { "done" })))
    }

    #[test]
    fn a_watched_task_draws_its_progress_and_erases_it() {
        let s = ending();
        let (child, mut terminal) = Running::start(s.port, &WATCH, false);
        let drawn = terminal.read_all();
        let (code, out) = child.end();
        assert_eq!(code, Some(0), "{drawn:?}");
        assert!(out.contains("state        done\n"), "{out}");
        let bar = format!("{ERASE}[############------------]  50%");
        assert_eq!(drawn.matches(&bar).count(), 2, "{drawn:?}");
        assert!(drawn.contains("writing N-Quads"), "{drawn:?}");
        assert!(drawn.ends_with(ERASE), "{drawn:?}");
    }

    #[test]
    fn quiet_draws_no_progress_on_a_terminal() {
        for quiet in ["-q", "--quiet"] {
            let s = ending();
            let args = [&WATCH[..], &[quiet]].concat();
            let (child, mut terminal) = Running::start(s.port, &args, false);
            assert_eq!(terminal.read_all(), "", "{quiet}");
            let (code, out) = child.end();
            assert_eq!(code, Some(0), "{quiet}");
            assert!(out.contains("state        done\n"), "{out}");
            assert_eq!(s.seen().len(), 3, "{quiet}");
        }
    }

    #[test]
    fn an_interrupt_erases_the_progress_line() {
        let s = Scripted::start(|_, _, _| (200, task("running")));
        let (child, mut terminal) = Running::start(s.port, &WATCH, false);
        terminal.read_until(|text| text.contains("writing N-Quads"));
        kill_process(Pid::from_child(&child.child), Signal::INT).unwrap();
        let drawn = terminal.read_all();
        let (code, out) = child.end();
        assert_eq!(code, Some(130), "{drawn:?}");
        assert!(drawn.ends_with(ERASE), "{drawn:?}");
        assert_eq!(out, "");
    }

    #[test]
    fn quiet_leaves_only_the_tables_of_a_watched_list() {
        let refreshes = |text: &str| text.matches("\x1b[H\x1b[2J").count();
        let args = ["server", "queries", "list", "--watch", "--interval", "0.1"];
        for quiet in [None, Some("--quiet")] {
            let s = Scripted::start(|_, _, _| (200, running()));
            let args: Vec<&str> = args.into_iter().chain(quiet).collect();
            let (child, mut terminal) = Running::start(s.port, &args, true);
            let text = terminal.read_until(|text| refreshes(text) >= 3);
            drop(child);
            assert!(text.contains("user:bob"), "{text:?}");
            assert_eq!(text.contains("updated "), quiet.is_none(), "{text:?}");
        }
    }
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
    let out = run(port, &["server", "queries", "list"]);
    common::assert_exit_code(&out, 0, &["server", "queries", "list"]);
    assert_eq!(common::stdout(&out), "no running queries\n");
    let out = run(port, &["server", "tasks", "list", "--dataset", "absent"]);
    common::assert_exit_code(&out, 0, &["server", "tasks", "list"]);
    assert_eq!(common::stdout(&out), "no tasks\n");
    for args in [
        &["server", "queries", "cancel", "--yes", "absent"][..],
        &["server", "tasks", "cancel", "--yes", "absent"],
        &["server", "tasks", "show", "absent"],
    ] {
        let out = run(port, args);
        common::assert_exit_code(&out, 1, args);
        assert!(
            common::stderr(&out).contains("\"absent\""),
            "{}",
            common::stderr(&out)
        );
    }
}

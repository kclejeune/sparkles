//! Layered dataset settings (spec C19) with a server process: `serve --settings`, a
//! reload on SIGHUP, a dataset of `--loc`, and `sparkles settings check`.

use crate::common;

use serde_json::{Value as J, json};
use std::io::{Read, Write};
use std::path::Path;
use std::process::Command;
#[cfg(feature = "auth")]
use std::process::Stdio;
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_sparkles");

/// A server started by the test, stopped when dropped.
struct Server {
    child: common::ServerProcess,
    port: u16,
}

impl Server {
    fn start(data: &Path, extra: &[&str]) -> Server {
        let log = data.with_extension("server.log");
        let (child, port) = common::ServerProcess::start(
            common::serve()
                .arg("--data-dir")
                .arg(data)
                .args(extra)
                .env_remove("SPARKLES_BACKUP_CONFIG"),
            &log,
        );
        let mut s = Server { child, port };
        let t0 = Instant::now();
        while s.call("GET", "/api/v1/server/ready", None).0 != 200 {
            assert!(
                s.child.try_wait().unwrap().is_none(),
                "server exited; see {log:?}"
            );
            assert!(
                t0.elapsed() < Duration::from_secs(30),
                "server did not become ready"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        s
    }

    fn call(&self, method: &str, path: &str, body: Option<J>) -> (u16, J) {
        let Ok(mut c) = std::net::TcpStream::connect(("127.0.0.1", self.port)) else {
            return (0, J::Null);
        };
        // a server that accepts and never answers fails the test instead of hanging it
        let _ = c.set_read_timeout(Some(Duration::from_secs(60)));
        let _ = c.set_write_timeout(Some(Duration::from_secs(60)));
        let body = body.map(|b| b.to_string()).unwrap_or_default();
        let _ = write!(
            c,
            "{method} {path} HTTP/1.0\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let mut buf = String::new();
        if c.read_to_string(&mut buf).is_err() {
            return (0, J::Null);
        }
        let Some((head, body)) = buf.split_once("\r\n\r\n") else {
            return (0, J::Null);
        };
        let status = head
            .split(' ')
            .nth(1)
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        (status, serde_json::from_str(body).unwrap_or(J::Null))
    }

    #[cfg(unix)]
    fn hup(&self) {
        use rustix::process::{Pid, Signal, kill_process};
        kill_process(Pid::from_child(&self.child), Signal::HUP).unwrap();
    }
}

/// Wait until `f` holds, for a reload that runs after the signal.
fn eventually(f: impl Fn() -> bool) {
    let t0 = Instant::now();
    while !f() {
        assert!(t0.elapsed() < Duration::from_secs(10), "timed out");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// A2 with a restart and SIGHUP, A4 at the start and on a reload, and A9.
#[test]
fn settings_file_restart_reload_and_declared_datasets() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let loc = dir.path().join("demo");
    let f = dir.path().join("settings.json");
    let f_arg = f.to_str().unwrap().to_string();
    let loc_arg = format!("demo={}", loc.display());

    // A4: a file that does not validate fails the start and `settings check`
    std::fs::write(
        &f,
        json!({"datasets": {"demo": {"assistant": {"send": "everything"}}}}).to_string(),
    )
    .unwrap();
    let out = Command::new(BIN)
        .args(["config", "check", &f_arg])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("everything"));
    let out = Command::new(BIN)
        .args([
            "serve",
            "--host",
            "127.0.0.1",
            "--port",
            "0",
            "--settings",
            &f_arg,
        ])
        .arg("--data-dir")
        .arg(&data)
        .output()
        .unwrap();
    assert!(!out.status.success());
    // Startup validates settings alongside model secrets and redacts input values.
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("invalid settings"), "{stderr}");
    assert!(!stderr.contains("everything"), "{stderr}");

    std::fs::write(
        &f,
        json!({"datasets": {"demo": {"assistant": {"historyDays": 30}}}}).to_string(),
    )
    .unwrap();
    let out = Command::new(BIN)
        .args(["config", "check", &f_arg])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let args = [
        "--watch-config=false",
        "--settings",
        f_arg.as_str(),
        "--mount",
        loc_arg.as_str(),
    ];
    {
        let s = Server::start(&data, &args);
        let (st, v) = s.call(
            "PATCH",
            "/api/v1/datasets/demo/settings/assistant",
            Some(json!({"historyDays": 7})),
        );
        assert_eq!(st, 200, "{v}");
        // A9
        let (st, v) = s.call("DELETE", "/api/v1/datasets/demo", None);
        assert_eq!((st, v["code"].as_str()), (409, Some("declared-dataset")));
        let (_, v) = s.call("GET", "/api/v1/datasets/demo", None);
        assert_eq!(v["declared"], true);
    }
    assert!(loc.join("assistant.json").exists());
    // a restart keeps the runtime value
    let s = Server::start(&data, &args);
    let (_, v) = s.call("GET", "/api/v1/datasets/demo/settings/assistant", None);
    assert_eq!(v["effective"]["historyDays"], 7);
    assert_eq!(v["sources"]["historyDays"], "runtime");
    #[cfg(unix)]
    check_settings_reload(&s, &f);
}

#[cfg(unix)]
fn check_settings_reload(s: &Server, f: &Path) {
    // SIGHUP reads a changed file, and the runtime value stays
    std::fs::write(
        f,
        json!({"datasets": {"demo": {"assistant": {"historyDays": 40, "explain": true}}}})
            .to_string(),
    )
    .unwrap();
    s.hup();
    eventually(|| {
        s.call("GET", "/api/v1/datasets/demo/settings/assistant", None)
            .1["effective"]["explain"]
            == true
    });
    let (_, v) = s.call("GET", "/api/v1/datasets/demo/settings/assistant", None);
    assert_eq!(v["effective"]["historyDays"], 7);
    let (st, v) = s.call(
        "DELETE",
        "/api/v1/datasets/demo/settings/assistant?field=historyDays",
        None,
    );
    assert_eq!(st, 200);
    assert_eq!(v["effective"]["historyDays"], 40);
    assert_eq!(v["sources"]["historyDays"], "declared");
    // A4: a file that no longer validates is logged and the previous one stays
    std::fs::write(
        f,
        json!({"datasets": {"demo": {"assistant": {"send": "everything"}}}}).to_string(),
    )
    .unwrap();
    s.hup();
    // Wait for the joint reload to finish before inspecting both file reports.
    eventually(|| s.call("GET", "/api/v1/server/settings", None).1["models"]["error"].is_string());
    let (_, status) = s.call("GET", "/api/v1/server/settings", None);
    for report in [&status, &status["models"]] {
        assert!(
            report["error"]
                .as_str()
                .is_some_and(|e| e.contains("invalid settings file")),
            "{status}"
        );
        assert!(report["errorAt"].is_string(), "{status}");
    }
    assert!(!status.to_string().contains("everything"), "{status}");
    let (_, v) = s.call("GET", "/api/v1/datasets/demo/settings/assistant", None);
    assert_eq!(v["effective"]["historyDays"], 40);
    assert_eq!(v["effective"]["explain"], true);

    std::fs::write(
        f,
        json!({"datasets": {"demo": {"assistant": {"historyDays": 50}}}}).to_string(),
    )
    .unwrap();
    s.hup();
    eventually(|| {
        s.call("GET", "/api/v1/server/settings", None).1["models"].get("error") == Some(&J::Null)
    });
    let (code, status) = s.call("GET", "/api/v1/server/settings", None);
    assert_eq!(code, 200, "{status}");
    for report in [&status, &status["models"]] {
        assert_eq!(report.get("error"), Some(&J::Null), "{status}");
        assert_eq!(report.get("errorAt"), Some(&J::Null), "{status}");
    }
    let (_, v) = s.call("GET", "/api/v1/datasets/demo/settings/assistant", None);
    assert_eq!(v["effective"]["historyDays"], 50);
}

/// The output of a command run against `s` with an empty home, so that no saved login
/// or memory configuration applies.
#[cfg(feature = "auth")]
struct Out {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

#[cfg(feature = "auth")]
impl Out {
    fn json(&self) -> J {
        serde_json::from_str(&self.stdout)
            .unwrap_or_else(|e| panic!("{e}: {}\n{}", self.stdout, self.stderr))
    }

    fn ok(self) -> Out {
        assert_eq!(self.code, Some(0), "{}\n{}", self.stdout, self.stderr);
        self
    }
}

#[cfg(feature = "auth")]
fn cli(s: &Server, home: &Path, args: &[&str], stdin: &str, env: &[(&str, &str)]) -> Out {
    let mut c = Command::new(BIN);
    c.args(args)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_STATE_HOME", home.join("state"))
        .env("SPARKLES_SERVER", format!("http://127.0.0.1:{}", s.port))
        .env_remove("SPARKLES_TOKEN")
        .env_remove("SPARKLES_MEMORY_DATASET")
        .env_remove("VISUAL")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in env {
        c.env(k, v);
    }
    let mut child = c.spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    // the pipes are read on threads, so that a command that never ends is killed after a
    // minute and the test fails with what it printed instead of hanging
    let drain = |r: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut r) = r {
                let _ = r.read_to_end(&mut buf);
            }
            String::from_utf8_lossy(&buf).into_owned()
        })
    };
    let out = drain(
        child
            .stdout
            .take()
            .map(|r| Box::new(r) as Box<dyn Read + Send>),
    );
    let err = drain(
        child
            .stderr
            .take()
            .map(|r| Box::new(r) as Box<dyn Read + Send>),
    );
    let t0 = Instant::now();
    let status = loop {
        if let Some(st) = child.try_wait().unwrap() {
            break Some(st);
        }
        if t0.elapsed() > Duration::from_secs(60) {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let (stdout, stderr) = (out.join().unwrap(), err.join().unwrap());
    let Some(status) = status else {
        panic!("sparkles {args:?} did not finish in 60 s\nstdout: {stdout}\nstderr: {stderr}");
    };
    Out {
        code: status.code(),
        stdout,
        stderr,
    }
}

/// An editor that writes `$EDIT_CONTENT` into the file. On its first run with
/// `$EDIT_RACE` set, it first sets `historyDays` with another command (to the digits of
/// the file name followed by 1), so that the
/// edit is sent against a stale ETag.
#[cfg(all(unix, feature = "auth"))]
fn editor(dir: &Path) -> String {
    let p = dir.join("editor.sh");
    std::fs::write(
        &p,
        "#!/bin/sh\n\
         if [ -n \"$EDIT_RACE\" ] && [ ! -e \"$EDIT_RACE\" ]; then\n\
           touch \"$EDIT_RACE\"\n\
           \"$SPARKLES_BIN\" config set --dataset demo assistant.historyDays=$(basename \"$EDIT_RACE\" | tr -dc 0-9)1 >/dev/null || exit 1\n\
         fi\n\
         printf '%s' \"$EDIT_CONTENT\" > \"$1\"\n",
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    p.to_str().unwrap().to_string()
}

#[cfg(all(unix, feature = "auth"))]
fn check_editor(s: &Server, home: &Path, dir: &Path) {
    // edit: the runtime layer in the editor, sent with If-Match
    let ed = editor(dir);
    let edit = |stdin: &str, content: &J, race: Option<&Path>| {
        let c = content.to_string();
        let r = race.map(|p| p.to_str().unwrap().to_string());
        let mut env = vec![
            ("EDITOR", ed.as_str()),
            ("SPARKLES_BIN", BIN),
            ("EDIT_CONTENT", c.as_str()),
        ];
        if let Some(r) = &r {
            env.push(("EDIT_RACE", r.as_str()));
        }
        cli(
            s,
            home,
            &["config", "edit", "--dataset", "demo", "assistant"],
            stdin,
            &env,
        )
    };
    let o = edit("", &json!({"historyDays": 9}), None).ok();
    assert!(o.stdout.contains("2 fields changed"), "{}", o.stdout);
    let (_, v) = s.call("GET", "/api/v1/datasets/demo/settings/assistant", None);
    assert_eq!(v["runtime"], json!({"historyDays": 9}));
    // a change made meanwhile is a 412: declining keeps the server's value
    let race = dir.join("race1");
    let o = edit("n\n", &json!({"historyDays": 12}), Some(&race));
    assert_eq!(o.code, Some(1));
    assert!(o.stderr.contains("since they were read"), "{}", o.stderr);
    let (_, v) = s.call("GET", "/api/v1/datasets/demo/settings/assistant", None);
    assert_eq!(v["effective"]["historyDays"], 11);
    // accepting opens the editor again on the current settings
    let race = dir.join("race2");
    let o = edit("y\n", &json!({"historyDays": 12}), Some(&race)).ok();
    assert!(o.stderr.contains("since they were read"), "{}", o.stderr);
    let (_, v) = s.call("GET", "/api/v1/datasets/demo/settings/assistant", None);
    assert_eq!(v["effective"]["historyDays"], 12);
    // a locked field in the editor is refused, and the user may decline to edit again
    let o = edit("n\n", &json!({"historyDays": 12, "send": "rows"}), None);
    assert_eq!(o.code, Some(1));
    assert!(o.stderr.contains("locks send"), "{}", o.stderr);
}

/// `sparkles settings get`, `set`, `edit`, `reset`, `diff` and `apply` against a server
/// whose settings file declares values and locks `assistant.send`.
#[cfg(feature = "auth")]
#[test]
fn settings_commands() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let f = dir.path().join("settings.json");
    std::fs::write(
        &f,
        json!({
            "defaults": { "locked": ["assistant.send"] },
            "datasets": { "demo": { "assistant": { "historyDays": 30 } } }
        })
        .to_string(),
    )
    .unwrap();
    let s = Server::start(
        &dir.path().join("data"),
        &["--settings", f.to_str().unwrap(), "--mem", "demo"],
    );
    let (st, v) = s.call(
        "POST",
        "/api/v1/datasets",
        Some(json!({"dbName": "other", "dbType": "mem"})),
    );
    assert!(st == 200 || st == 201, "{st} {v}");
    let run = |args: &[&str]| cli(&s, &home, args, "", &[]);

    // get: each field with its source
    let o = run(&["config", "show", "--dataset", "demo", "assistant"]).ok();
    let line = |field: &str| {
        o.stdout
            .lines()
            .find(|l| l.split_whitespace().next() == Some(field))
            .unwrap_or_else(|| panic!("{field} in {}", o.stdout))
            .to_string()
    };
    assert!(line("send").contains("locked"), "{}", o.stdout);
    assert!(line("historyDays").contains("declared"), "{}", o.stdout);
    assert!(line("ask").contains("default"), "{}", o.stdout);
    let j = run(&["config", "show", "--dataset", "demo", "--format", "json"])
        .ok()
        .json();
    assert_eq!(j["kinds"]["assistant"]["effective"]["historyDays"], 30);
    assert!(j["kinds"]["memory"].is_object());

    // set: values read as JSON or as strings, one PATCH per kind
    let o = run(&[
        "config",
        "set",
        "--dataset",
        "demo",
        "assistant.historyDays=7",
        "memory.consolidatedGraph=urn:x:consolidated",
        "assistant.explain=true",
    ])
    .ok();
    assert!(
        o.stdout.contains("assistant.historyDays = 7  (runtime)"),
        "{}",
        o.stdout
    );
    let j = run(&[
        "config",
        "show",
        "--dataset",
        "demo",
        "assistant",
        "--layer",
        "runtime",
        "--format",
        "json",
    ])
    .ok()
    .json();
    assert_eq!(j, json!({"historyDays": 7, "explain": true}));
    let j = run(&[
        "config",
        "show",
        "--dataset",
        "demo",
        "memory",
        "--format",
        "json",
    ])
    .ok()
    .json();
    assert_eq!(j["effective"]["consolidatedGraph"], "urn:x:consolidated");
    assert_eq!(j["sources"]["consolidatedGraph"], "runtime");
    // a locked field is refused, and the message says why
    let o = run(&[
        "config",
        "set",
        "--dataset",
        "demo",
        "assistant.send=documents",
    ]);
    assert_eq!(o.code, Some(1));
    assert!(o.stderr.contains("locks send"), "{}", o.stderr);
    assert!(o.stderr.contains("settings file"), "{}", o.stderr);
    let o = run(&["config", "set", "--dataset", "demo", "nosuch.x=1"]);
    assert_eq!(o.code, Some(1));
    assert!(o.stderr.contains("unknown settings kind"), "{}", o.stderr);

    // diff: the runtime values against the declared values and defaults
    let o = run(&["config", "diff"]).ok();
    assert!(
        o.stdout
            .contains("/demo assistant.historyDays: runtime 7, declared 30"),
        "{}",
        o.stdout
    );
    assert!(
        o.stdout
            .contains("/demo assistant.explain: runtime true, default false"),
        "{}",
        o.stdout
    );
    let j = run(&["config", "diff", "--dataset", "other", "--format", "json"])
        .ok()
        .json();
    assert_eq!(j["differences"], json!([]));

    #[cfg(unix)]
    check_editor(&s, &home, dir.path());
    #[cfg(not(unix))]
    {
        // Set the same runtime layer without a POSIX shell editor.
        run(&[
            "config",
            "reset",
            "--yes",
            "--dataset",
            "demo",
            "assistant.explain",
        ])
        .ok();
        run(&[
            "config",
            "set",
            "--dataset",
            "demo",
            "assistant.historyDays=12",
        ])
        .ok();
    }

    // get names the declared value that a runtime value overrides
    let o = run(&["config", "show", "--dataset", "demo", "assistant"]).ok();
    let history = o
        .stdout
        .lines()
        .find(|l| l.split_whitespace().next() == Some("historyDays"))
        .unwrap_or_default();
    assert!(
        history.contains("runtime, overrides declared 30") && history.ends_with("12"),
        "{}",
        o.stdout
    );
    let j = run(&[
        "config",
        "show",
        "--dataset",
        "demo",
        "assistant",
        "--format",
        "json",
    ])
    .ok()
    .json();
    assert_eq!(
        j["overrides"],
        json!([{"path": "historyDays", "declared": 30, "runtime": 12}])
    );

    // reset: one field, then a whole kind, each saying which value applies now
    let o = run(&[
        "config",
        "reset",
        "--yes",
        "--dataset",
        "demo",
        "assistant.historyDays",
    ])
    .ok();
    assert!(
        o.stdout
            .contains("assistant.historyDays on /demo = 30, the declared value applies"),
        "{}",
        o.stdout
    );
    let o = run(&["config", "reset", "--yes", "--dataset", "demo", "memory"]).ok();
    assert!(
        o.stdout.contains("memory on /demo: runtime layer cleared"),
        "{}",
        o.stdout
    );
    assert!(
        o.stdout.contains("consolidatedGraph") && o.stdout.contains("the default applies"),
        "{}",
        o.stdout
    );
    let (_, v) = s.call("GET", "/api/v1/datasets/demo/settings/memory", None);
    assert_eq!(v["runtime"], json!({}));

    // apply: defaults to every dataset, entries to theirs, locks reported
    let file = dir.path().join("apply.json");
    std::fs::write(
        &file,
        json!({
            "defaults": { "assistant": { "explain": true }, "locked": ["assistant.explain"] },
            "datasets": {
                "other": { "assistant": { "historyDays": 3 } },
                "ghost": { "assistant": { "historyDays": 4 } }
            }
        })
        .to_string(),
    )
    .unwrap();
    let o = run(&["config", "apply", file.to_str().unwrap()]).ok();
    assert!(
        o.stdout.contains("/other assistant: explain, historyDays"),
        "{}",
        o.stdout
    );
    assert!(o.stdout.contains("/ghost: skipped"), "{}", o.stdout);
    assert!(
        o.stdout.contains("assistant.explain (defaults)"),
        "{}",
        o.stdout
    );
    let (_, v) = s.call("GET", "/api/v1/datasets/other/settings/assistant", None);
    assert_eq!(v["runtime"], json!({"explain": true, "historyDays": 3}));
    assert_eq!(v["locked"], json!(["send"]));
    // a null in an entry resets that field, over a value the defaults give it too
    std::fs::write(
        &file,
        json!({
            "defaults": { "assistant": { "historyDays": 9 } },
            "datasets": { "other": { "assistant": { "historyDays": null } } }
        })
        .to_string(),
    )
    .unwrap();
    run(&["config", "apply", file.to_str().unwrap()]).ok();
    let (_, v) = s.call("GET", "/api/v1/datasets/other/settings/assistant", None);
    assert_eq!(v["runtime"], json!({"explain": true}));
    // a patch that a lock refuses fails that dataset only
    std::fs::write(
        &file,
        json!({ "datasets": {
            "demo": { "assistant": { "send": "documents" } },
            "other": { "assistant": { "historyDays": 5 } }
        } })
        .to_string(),
    )
    .unwrap();
    let o = run(&[
        "config",
        "apply",
        file.to_str().unwrap(),
        "--format",
        "json",
    ]);
    assert_eq!(o.code, Some(1));
    let j = o.json();
    assert_eq!(j["failed"][0]["dataset"], "demo");
    assert_eq!(j["failed"][0]["code"], "locked-by-config");
    assert_eq!(j["failed"][0]["fields"], json!(["send"]));
    assert_eq!(j["applied"][0]["dataset"], "other");
    // a file that does not validate patches nothing
    std::fs::write(
        &file,
        json!({"defaults": {"assistant": {"send": "x"}}}).to_string(),
    )
    .unwrap();
    assert_eq!(
        run(&["config", "apply", file.to_str().unwrap()]).code,
        Some(1)
    );
}

/// A8: `sparkles memory init` turns on server-side ingestion for the fields that have
/// their default, lists the extract providers, leaves a locked `send` alone and says
/// so, and `--no-ingest` skips it. Then the maintenance commands of C18 §8.3 and §8.4.
#[cfg(feature = "memory")]
#[test]
fn memory_init_and_maintenance() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let models = dir.path().join("models.json");
    let pair = json!([{"provider": "local", "model": "qwen3:8b"}]);
    std::fs::write(
        &models,
        json!({
            "providers": { "local": { "kind": "ollama", "endpoint": "http://127.0.0.1:9" } },
            "roles": { "draft": pair, "extract": pair }
        })
        .to_string(),
    )
    .unwrap();
    let f = dir.path().join("settings.json");
    std::fs::write(
        &f,
        json!({ "datasets": { "locked": { "locked": ["assistant.send"] } } }).to_string(),
    )
    .unwrap();
    let s = Server::start(
        &dir.path().join("data"),
        &[
            "--settings",
            f.to_str().unwrap(),
            "--model-config",
            models.to_str().unwrap(),
            "--mem",
            "fresh",
            "--mem",
            "locked",
            "--mem",
            "plain",
        ],
    );
    let mem = |ds: &str, args: &[&str]| {
        let mut a = vec!["ai", "memory", "--dataset", ds];
        a.extend_from_slice(args);
        cli(&s, &home, &a, "", &[])
    };

    let j = mem("fresh", &["init", "--format", "json"]).ok().json();
    let a = &j["assistant"];
    assert_eq!(a["status"], "changed", "{j:#}");
    let fields: Vec<&str> = a["changed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["field"].as_str().unwrap())
        .collect();
    assert_eq!(fields, ["enabled", "ingest", "send"]);
    assert_eq!(a["extract"]["providers"][0]["provider"], "local", "{j:#}");
    assert_eq!(a["extract"]["providers"][0]["send"], "documents");
    assert!(a["note"].as_str().unwrap().contains("rows"));
    let (_, v) = s.call("GET", "/api/v1/datasets/fresh/settings/assistant", None);
    assert_eq!(v["effective"]["send"], "documents");
    assert_eq!(v["sources"]["ingest"], "runtime");
    // a second init leaves the runtime values alone
    let j = mem("fresh", &["init", "--format", "json"]).ok().json();
    assert_eq!(j["assistant"]["status"], "unchanged");
    assert_eq!(j["assistant"]["unchanged"][2]["source"], "runtime");

    // send locked at schema: left alone and reported
    let o = mem("locked", &["init"]).ok();
    assert!(
        o.stdout
            .contains("assistant: set enabled = true, ingest = true"),
        "{}",
        o.stdout
    );
    assert!(
        o.stdout
            .contains("assistant: left send at \"schema\" (locked by the server's settings file)"),
        "{}",
        o.stdout
    );
    assert!(
        o.stdout.contains("local/qwen3:8b (send \"schema\""),
        "{}",
        o.stdout
    );
    assert!(!o.stdout.contains("note:"), "{}", o.stdout);
    let (_, v) = s.call("GET", "/api/v1/datasets/locked/settings/assistant", None);
    assert_eq!(v["effective"]["send"], "schema");

    // --no-ingest
    let j = mem("plain", &["init", "--no-ingest", "--format", "json"])
        .ok()
        .json();
    assert_eq!(j["assistant"]["status"], "skipped");
    let (_, v) = s.call("GET", "/api/v1/datasets/plain/settings/assistant", None);
    assert_eq!(v["runtime"], json!({}));

    // maintenance: two sessions assert the same fact about known entities
    cli(
        &s,
        &home,
        &[
            "update",
            "--dataset",
            "plain",
            "INSERT DATA { GRAPH <urn:x:curated> { <http://example.org/kai> \
             <http://example.org/memberOf> <http://example.org/payments> . \
             <http://example.org/ana> a <http://example.org/Person> } }",
        ],
        "",
        &[],
    )
    .ok();
    for n in ["s1", "s2"] {
        let (st, v) = s.call(
            "POST",
            "/api/v1/datasets/plain/memory/facts",
            Some(json!({
                "graph": format!("<urn:x-sparkles:import/kc/sessions/{n}>"),
                "facts": [{ "s": "<http://example.org/ana>", "p": "<http://example.org/memberOf>",
                            "o": "<http://example.org/payments>" }],
            })),
        );
        assert_eq!(st, 200, "{v}");
    }
    let o = mem("plain", &["consolidate", "--dry-run"]);
    assert_eq!(o.code, Some(1), "{}", o.stdout);
    assert!(o.stderr.contains("consolidatedGraph"), "{}", o.stderr);
    cli(
        &s,
        &home,
        &[
            "config",
            "set",
            "--dataset",
            "plain",
            "memory.consolidatedGraph=urn:x:consolidated",
            "memory.consolidation.every=1h",
        ],
        "",
        &[],
    )
    .ok();
    let j = mem("plain", &["consolidate", "--dry-run", "--format", "json"])
        .ok()
        .json();
    assert_eq!(j["status"], "done", "{j:#}");
    assert_eq!(j["result"]["outcome"], "dry-run", "{j:#}");
    assert_eq!(j["result"]["repeated"], 1, "{j:#}");
    let o = mem("plain", &["consolidate"]).ok();
    assert!(
        o.stdout.contains("proposed on the branch consolidation."),
        "{}",
        o.stdout
    );
    let j = mem(
        "plain",
        &["consolidate", "--dry-run", "--no-wait", "--format", "json"],
    )
    .ok()
    .json();
    assert!(j["id"].is_string(), "{j:#}");
    // retention needs `after` without a setting
    let o = mem("plain", &["retention", "--dry-run"]);
    assert_eq!(o.code, Some(1));
    assert!(o.stderr.contains("after"), "{}", o.stderr);
    let o = mem("plain", &["retention", "--after", "1d", "--dry-run"]).ok();
    assert!(
        o.stdout.contains("retention of /plain after 1d"),
        "{}",
        o.stdout
    );
    // the sessions written a moment ago are kept, and the output says why
    assert!(o.stdout.contains("  kept: recent"), "{}", o.stdout);
    let o = mem("plain", &["maintenance"]).ok();
    assert!(o.stdout.contains("consolidation: every 1h"), "{}", o.stdout);
    assert!(o.stdout.contains("next run due"), "{}", o.stdout);
    assert!(
        o.stdout.contains("retention: not configured"),
        "{}",
        o.stdout
    );
    // the consolidation branch waits for review
    assert!(o.stdout.contains("\nreview: "), "{}", o.stdout);
    assert!(
        o.stdout.contains("\n  consolidation: 1 since "),
        "{}",
        o.stdout
    );
    let j = mem("plain", &["maintenance", "--format", "json"])
        .ok()
        .json();
    assert_eq!(j["consolidation"]["nextRun"], "due", "{j:#}");
    assert_eq!(j["review"]["kinds"]["consolidation"]["open"], 1, "{j:#}");
}

/// Declared prefixes (spec C20) with a server process: `settings set`, `reset` and
/// `diff` on the `prefixes` kind, a removal of a declared prefix that outlives a
/// restart, a locked prefix, and `settings check` with its warning and errors.
#[cfg(feature = "auth")]
#[test]
fn declared_prefixes() {
    const NOTES: &str = "https://kclj.io/sparkles/memory/notes/";
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let f = dir.path().join("settings.json");
    std::fs::write(
        &f,
        json!({
            "defaults": {
                "prefixes": {"kclj": "https://kclj.io/sparkles/", "mem": "https://example.org/mem#"},
                "locked": ["prefixes.kclj"]
            },
            "datasets": {"slurp": {"prefixes": {"notes": NOTES}}}
        })
        .to_string(),
    )
    .unwrap();
    let f_arg = f.to_str().unwrap().to_string();
    let check = |args: &[&str]| {
        Command::new(BIN)
            .args(["config", "check"])
            .args(args)
            .output()
            .unwrap()
    };
    // valid, with a warning for the shadowed mem:
    let o = check(&[&f_arg]);
    let err = String::from_utf8_lossy(&o.stderr).into_owned();
    assert!(o.status.success(), "{err}");
    assert!(
        err.contains("warning") && err.contains("well-known mem:"),
        "{err}"
    );
    // a bad name, and more declared prefixes than --max-prefixes, fail it
    let bad = dir.path().join("bad.json");
    std::fs::write(
        &bad,
        json!({"defaults": {"prefixes": {"bad name": "https://x/"}}}).to_string(),
    )
    .unwrap();
    assert!(!check(&[bad.to_str().unwrap()]).status.success());
    let o = check(&[&f_arg, "--max-prefixes", "2"]);
    assert!(
        !o.status.success(),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );

    let data = dir.path().join("data");
    let loc_arg = format!("slurp={}", dir.path().join("slurp").display());
    let args = ["--settings", f_arg.as_str(), "--mount", loc_arg.as_str()];
    let run = |s: &Server, a: &[&str]| cli(s, &home, a, "", &[]);
    {
        let s = Server::start(&data, &args);
        let (st, v) = s.call("GET", "/api/v1/datasets/slurp/settings/prefixes", None);
        assert_eq!(st, 200, "{v}");
        assert_eq!(v["prefixes"]["notes"], NOTES);
        let o = run(
            &s,
            &[
                "config",
                "set",
                "--dataset",
                "slurp",
                "prefixes.ex=http://ex.org/",
                "prefixes.notes=null",
            ],
        )
        .ok();
        assert!(o.stdout.contains("prefixes.ex"), "{}", o.stdout);
        let o = run(
            &s,
            &[
                "config",
                "set",
                "--dataset",
                "slurp",
                "prefixes.kclj=https://other/",
            ],
        );
        assert_ne!(o.code, Some(0));
        assert!(o.stderr.contains("lock"), "{}", o.stderr);
        let o = run(&s, &["config", "diff", "--dataset", "slurp"]).ok();
        assert!(o.stdout.contains("prefixes.notes"), "{}", o.stdout);
    }
    // the removal outlives a restart, and a reset brings the declared value back
    let s = Server::start(&data, &args);
    let (_, v) = s.call("GET", "/api/v1/datasets/slurp/settings/prefixes", None);
    assert!(v["prefixes"].get("notes").is_none(), "{v}");
    assert_eq!(v["prefixes"]["ex"], "http://ex.org/");
    run(
        &s,
        &[
            "config",
            "reset",
            "--yes",
            "--dataset",
            "slurp",
            "prefixes.notes",
        ],
    )
    .ok();
    let (_, v) = s.call("GET", "/api/v1/datasets/slurp/settings/prefixes", None);
    assert_eq!(v["prefixes"]["notes"], NOTES);
    let j = run(
        &s,
        &[
            "config",
            "show",
            "--dataset",
            "slurp",
            "prefixes",
            "--format",
            "json",
        ],
    )
    .ok()
    .json();
    assert_eq!(j["sources"]["kclj"], "locked");
    assert_eq!(j["warnings"][0]["prefix"], "mem");
}

#[test]
fn index_settings_resolve_per_dataset_and_survive_server_restart() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    let one = temp.path().join("one");
    let two = temp.path().join("two");
    let settings = temp.path().join("settings.json");
    std::fs::write(
        &settings,
        json!({
            "defaults": {"index": {"patterns": true}},
            "datasets": {"two": {
                "index": {"vocabCodec": "front"},
                "locked": ["index.vocabCodec"]
            }}
        })
        .to_string(),
    )
    .unwrap();
    let two_loc = format!("two={}", two.display());
    let one_loc = format!("one={}", one.display());
    let args = [
        "--vocab-codec",
        "fsst",
        "--no-patterns",
        "--settings",
        settings.to_str().unwrap(),
        "--mount",
        &one_loc,
        "--mount",
        &two_loc,
    ];
    let one_index = "/api/v1/datasets/one/settings/index";
    let two_index = "/api/v1/datasets/two/settings/index";
    {
        let server = Server::start(&data, &args);
        let (status, first) = server.call("GET", one_index, None);
        assert_eq!(status, 200, "{first}");
        assert_eq!(
            first["effective"],
            json!({"vocabCodec": "fsst", "patterns": true})
        );
        assert_eq!(first["sources"]["vocabCodec"], "default");
        assert!(first["declared"].get("vocabCodec").is_none());
        assert_eq!(first["sources"]["patterns"], "declared");
        let (status, second) = server.call("GET", two_index, None);
        assert_eq!(status, 200, "{second}");
        assert_eq!(
            second["effective"],
            json!({"vocabCodec": "front", "patterns": true})
        );
        assert_eq!(second["sources"]["vocabCodec"], "locked");
        let (status, locked) = server.call("PATCH", two_index, Some(json!({"vocabCodec": "fsst"})));
        assert_eq!(
            (status, locked["code"].as_str()),
            (409, Some("locked-by-config"))
        );
        for wrong in [
            json!({"vocabCodec": "zstd"}),
            json!({"patterns": "off"}),
            json!({"iriEncoding": null}),
        ] {
            let (status, msg) = server.call("PATCH", one_index, Some(wrong));
            assert_eq!((status, msg["code"].as_str()), (400, Some("bad-settings")));
        }

        #[cfg(feature = "auth")]
        {
            cli(
                &server,
                temp.path(),
                &[
                    "config",
                    "set",
                    "--dataset",
                    "one",
                    "index.vocabCodec=front",
                    "index.patterns=false",
                ],
                "",
                &[],
            )
            .ok();
        }
        #[cfg(not(feature = "auth"))]
        {
            let (status, msg) = server.call(
                "PATCH",
                one_index,
                Some(json!({"vocabCodec": "front", "patterns": false})),
            );
            assert_eq!(status, 200, "{msg}");
        }
        let (_, first) = server.call("GET", one_index, None);
        assert_eq!(first["sources"]["vocabCodec"], "runtime");
        assert_eq!(first["sources"]["patterns"], "runtime");
    }
    let saved: J =
        serde_json::from_slice(&std::fs::read(one.join("index-settings.json")).unwrap()).unwrap();
    assert_eq!(
        saved,
        json!({"format": 1, "vocabCodec": "front", "patterns": false})
    );

    let stats = |loc: &Path| {
        let output = Command::new(BIN)
            .args(["dataset", "stats", "--patterns", "--store"])
            .arg(loc)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    assert!(stats(&one).contains("vocabulary fsst"));
    assert!(stats(&two).contains("vocabulary front"));
    let output = Command::new(BIN)
        .args(["dataset", "compact", "--vocab-codec", "fsst", "--store"])
        .arg(&one)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("dataset index settings choose vocabulary codec front")
    );
    let current = stats(&one);
    assert!(current.contains("vocabulary front"), "{current}");
    assert!(current.contains("turned off for this build"), "{current}");

    let server = Server::start(&data, &args);
    let (_, first) = server.call("GET", one_index, None);
    assert_eq!(
        first["effective"],
        json!({"vocabCodec": "front", "patterns": false})
    );
    std::fs::write(
        &settings,
        r#"{"defaults":{"index":{"patterns":true},"locked":["index.patterns"]}}"#,
    )
    .unwrap();
    #[cfg(unix)]
    server.hup();
    #[cfg(not(unix))]
    let server = {
        drop(server);
        Server::start(&data, &args)
    };
    eventually(|| server.call("GET", one_index, None).1["sources"]["patterns"] == "locked");
    let (_, first) = server.call("GET", one_index, None);
    assert_eq!(
        first["effective"],
        json!({"vocabCodec": "front", "patterns": true})
    );
    assert_eq!(first["runtime"]["patterns"], false);
    assert_eq!(first["overridden"], json!(["patterns"]));
    let (status, reset) = server.call("DELETE", one_index, None);
    assert_eq!(status, 200, "{reset}");
    assert_eq!(
        reset["effective"],
        json!({"vocabCodec": "fsst", "patterns": true})
    );
    assert!(!one.join("index-settings.json").exists());

    compact_for_index_test(&server, "one");
    drop(server);
    let current = stats(&one);
    assert!(current.contains("vocabulary fsst"), "{current}");
    assert!(current.contains("default table"), "{current}");

    std::fs::write(&settings, r#"{"defaults":{"index":{"blockCodec":"lz4"}}}"#).unwrap();
    let invalid = Command::new(BIN)
        .args(["config", "check"])
        .arg(&settings)
        .output()
        .unwrap();
    assert!(!invalid.status.success());
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("blockCodec"));
}

fn compact_for_index_test(server: &Server, name: &str) {
    let (name, query) = name
        .split_once('@')
        .map_or((name, String::new()), |(ds, b)| {
            (ds, format!("?branch={b}"))
        });
    let (status, task) = server.call(
        "POST",
        &format!("/api/v1/datasets/{name}/compact{query}"),
        None,
    );
    assert_eq!(status, 202, "{task}");
    let task_url = format!("/api/v1/server/tasks/{}", task["id"].as_str().unwrap());
    eventually(|| {
        let (_, task) = server.call("GET", &task_url, None);
        if task["finished"].is_null() {
            return false;
        }
        assert_eq!(task["success"], true, "{task}");
        true
    });
}

#[test]
fn existing_server_codec_is_inherited_and_dataset_rename_rebinds_index_policy() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    let settings = temp.path().join("settings.json");
    std::fs::write(
        &settings,
        r#"{"datasets":{"renamed":{"index":{"vocabCodec":"front"}}}}"#,
    )
    .unwrap();
    {
        let server = Server::start(&data, &["--vocab-codec", "fsst"]);
        let (status, result) = server.call(
            "POST",
            "/api/v1/datasets",
            Some(json!({"dbName": "legacy", "dbType": "tdb2"})),
        );
        assert!(status == 200 || status == 201, "{status} {result}");
    }

    fsst_store(&data.join("databases/legacy"));

    let server = Server::start(&data, &["--settings", settings.to_str().unwrap()]);
    let main = "/api/v1/datasets/legacy/settings/index";
    let branch = "/api/v1/datasets/legacy/settings/index?branch=work";
    let (_, before) = server.call("GET", main, None);
    assert_eq!(before["effective"]["vocabCodec"], "fsst");
    assert_eq!(before["sources"]["vocabCodec"], "default");
    let (status, created) = server.call(
        "POST",
        "/api/v1/datasets/legacy/branches",
        Some(json!({"name": "work"})),
    );
    assert_eq!(status, 201, "{created}");
    let (status, selected) = server.call("GET", branch, None);
    assert_eq!(status, 200, "{selected}");
    assert_eq!(selected["effective"], before["effective"]);
    let (status, changed) = server.call("PATCH", branch, Some(json!({"patterns": false})));
    assert_eq!(status, 200, "{changed}");
    let (_, main_policy) = server.call("GET", main, None);
    assert_eq!(
        main_policy["effective"],
        json!({"vocabCodec": "fsst", "patterns": false})
    );

    let (status, response) = server.call("PATCH", main, Some(json!({"vocabCodec": "front"})));
    assert_eq!(status, 200, "{response}");
    compact_for_index_test(&server, "legacy@work");
    let (status, response) = server.call("DELETE", &format!("{main}?field=vocabCodec"), None);
    assert_eq!(status, 200, "{response}");
    let (_, main_defaults) = server.call("GET", main, None);
    let (_, branch_defaults) = server.call("GET", branch, None);
    assert_eq!(main_defaults["effective"]["vocabCodec"], "fsst");
    assert_eq!(branch_defaults["effective"]["vocabCodec"], "front");
    assert_eq!(branch_defaults["sources"]["vocabCodec"], "default");

    let fsst = |name: &str| {
        let root = data.join("databases").join(name);
        let meta = index_meta(&root);
        assert_eq!(meta["quads"], 1, "{meta}");
        meta["features"]
            .as_array()
            .unwrap()
            .contains(&json!("fsst-vocab"))
    };
    compact_for_index_test(&server, "legacy");
    assert!(fsst("legacy"));
    let (status, renamed) = server.call(
        "PATCH",
        "/api/v1/datasets/legacy",
        Some(json!({"name": "renamed"})),
    );
    assert_eq!(status, 200, "{renamed}");
    let (status, renamed) = server.call("GET", "/api/v1/datasets/renamed/settings/index", None);
    assert_eq!(status, 200, "{renamed}");
    assert_eq!(
        renamed["effective"],
        json!({"vocabCodec": "front", "patterns": false})
    );
    assert_eq!(renamed["sources"]["vocabCodec"], "declared");
    assert!(fsst("renamed"));
    compact_for_index_test(&server, "renamed");
    assert!(!fsst("renamed"));
}

fn fsst_store(path: &Path) {
    use sparkles::builder::{BuildOptions, VocabCodec};
    use sparkles::io::{RdfFormat, Source};
    use sparkles::store::{Store, StoreOptions};

    let store = Store::open(
        path,
        StoreOptions {
            build: BuildOptions {
                vocab_codec: Some(VocabCodec::Fsst),
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .unwrap();
    store
        .load(&[Source::from_bytes(
            b"<urn:a> <urn:p> <urn:b> .\n".to_vec(),
            RdfFormat::NQuads,
            None,
        )])
        .unwrap();
}

#[test]
fn index_settings_put_omitting_codec_keeps_inherited_fsst() {
    let temp = tempfile::tempdir().unwrap();
    let db = temp.path().join("db");
    fsst_store(&db);
    let loc = format!("demo={}", db.display());
    let server = Server::start(&temp.path().join("data"), &["--mount", &loc]);
    let (status, response) = server.call(
        "PUT",
        "/api/v1/datasets/demo/settings/index",
        Some(json!({"patterns": false})),
    );
    assert_eq!(status, 200, "{response}");
    assert_eq!(response["runtime"], json!({"patterns": false}));
    assert_eq!(response["sources"]["vocabCodec"], "default");
    assert_eq!(response["effective"]["vocabCodec"], "fsst");
    compact_for_index_test(&server, "demo");
    assert!(
        index_meta(&db)["features"]
            .as_array()
            .unwrap()
            .contains(&json!("fsst-vocab"))
    );
}

#[test]
fn index_settings_put_omitting_patterns_keeps_invocation_default() {
    let temp = tempfile::tempdir().unwrap();
    let server = Server::start(
        &temp.path().join("data"),
        &["--mem", "demo", "--no-patterns"],
    );
    let (status, response) = server.call(
        "PUT",
        "/api/v1/datasets/demo/settings/index",
        Some(json!({"vocabCodec": "fsst"})),
    );
    assert_eq!(status, 200, "{response}");
    assert_eq!(response["runtime"], json!({"vocabCodec": "fsst"}));
    assert_eq!(response["effective"]["patterns"], false);
}

#[test]
fn index_settings_put_explicit_inherited_codec_keeps_a_durable_pin() {
    let temp = tempfile::tempdir().unwrap();
    let db = temp.path().join("db");
    let data = temp.path().join("data");
    fsst_store(&db);
    let loc = format!("demo={}", db.display());
    {
        let server = Server::start(&data, &["--mount", &loc]);
        let (status, response) = server.call(
            "PUT",
            "/api/v1/datasets/demo/settings/index",
            Some(json!({"vocabCodec": "fsst"})),
        );
        assert_eq!(status, 200, "{response}");
        assert_eq!(response["runtime"], json!({"vocabCodec": "fsst"}));
        assert_eq!(response["sources"]["vocabCodec"], "runtime");
    }
    let server = Server::start(&data, &["--vocab-codec", "front", "--mount", &loc]);
    let (_, response) = server.call("GET", "/api/v1/datasets/demo/settings/index", None);
    assert_eq!(response["effective"]["vocabCodec"], "fsst");
    assert_eq!(response["sources"]["vocabCodec"], "runtime");
}

fn index_meta(root: &Path) -> J {
    let current = std::fs::read_to_string(root.join("CURRENT")).unwrap();
    serde_json::from_slice(&std::fs::read(root.join(current.trim()).join("meta.json")).unwrap())
        .unwrap()
}

#[cfg(feature = "auth")]
#[test]
fn index_settings_diff_uses_the_servers_base() {
    let temp = tempfile::tempdir().unwrap();
    let db = temp.path().join("db");
    fsst_store(&db);
    let loc = format!("demo={}", db.display());
    for codec_flags in [vec![], vec!["--vocab-codec", "fsst"]] {
        let mut flags = vec!["--mount", &loc, "--no-patterns"];
        flags.extend(codec_flags);
        let server = Server::start(&temp.path().join("data"), &flags);
        let run_diff = || {
            cli(
                &server,
                temp.path(),
                &["config", "diff", "--dataset", "demo", "--format", "json"],
                "",
                &[],
            )
            .ok()
            .json()
        };
        let url = "/api/v1/datasets/demo/settings/index";
        let (status, response) = server.call(
            "PUT",
            url,
            Some(json!({"vocabCodec": "front", "patterns": true})),
        );
        assert_eq!(status, 200, "{response}");
        assert_eq!(
            response["base"],
            json!({"vocabCodec": "fsst", "patterns": false})
        );
        let diff = run_diff();
        assert_eq!(
            diff["differences"],
            json!([
                {"dataset": "demo", "kind": "index", "field": "patterns",
                 "runtime": true, "base": false, "baseSource": "default"},
                {"dataset": "demo", "kind": "index", "field": "vocabCodec",
                 "runtime": "front", "base": "fsst", "baseSource": "default"}
            ])
        );
        let (status, response) = server.call(
            "PUT",
            url,
            Some(json!({"vocabCodec": "fsst", "patterns": false})),
        );
        assert_eq!(status, 200, "{response}");
        assert_eq!(run_diff()["differences"], json!([]));
    }
}

#[test]
fn in_memory_index_settings_rebind_after_dataset_rename() {
    let temp = tempfile::tempdir().unwrap();
    let settings = temp.path().join("settings.json");
    std::fs::write(
        &settings,
        r#"{"datasets":{"renamed":{"index":{"vocabCodec":"fsst"}}}}"#,
    )
    .unwrap();
    let server = Server::start(
        &temp.path().join("data"),
        &["--settings", settings.to_str().unwrap()],
    );
    let (status, result) = server.call(
        "POST",
        "/api/v1/datasets",
        Some(json!({"dbName": "original", "dbType": "mem"})),
    );
    assert!(status == 200 || status == 201, "{status} {result}");
    let (status, result) = server.call(
        "PATCH",
        "/api/v1/datasets/original/settings/index",
        Some(json!({"patterns": false})),
    );
    assert_eq!(status, 200, "{result}");
    assert_eq!(
        result["effective"],
        json!({"vocabCodec": "front", "patterns": false})
    );
    let (status, result) = server.call(
        "PATCH",
        "/api/v1/datasets/original",
        Some(json!({"name": "renamed"})),
    );
    assert_eq!(status, 200, "{result}");
    let (status, result) = server.call("GET", "/api/v1/datasets/renamed/settings/index", None);
    assert_eq!(status, 200, "{result}");
    assert_eq!(result["sources"]["vocabCodec"], "declared");
    assert_eq!(result["runtime"], json!({"patterns": false}));
    assert_eq!(
        result["effective"],
        json!({"vocabCodec": "fsst", "patterns": false})
    );

    compact_for_index_test(&server, "renamed");
    #[cfg(unix)]
    {
        std::fs::write(&settings, "{}").unwrap();
        server.hup();
        eventually(|| {
            server
                .call("GET", "/api/v1/datasets/renamed/settings/index", None)
                .1["sources"]["vocabCodec"]
                == "default"
        });
        let (_, result) = server.call("GET", "/api/v1/datasets/renamed/settings/index", None);
        assert_eq!(result["effective"]["vocabCodec"], "fsst");
    }
}

#[test]
fn index_settings_override_notices_cover_standalone_build_flags() {
    let temp = tempfile::tempdir().unwrap();
    let db = temp.path().join("db");
    let input = temp.path().join("input.nt");
    std::fs::write(&input, "<urn:a> <urn:p> <urn:b> .\n").unwrap();
    {
        let store = sparkles::store::Store::open(&db, Default::default()).unwrap();
        store
            .set_index_settings(sparkles::store::IndexSettings {
                vocab_codec: Some(sparkles::builder::VocabCodec::Fsst),
                patterns: Some(true),
            })
            .unwrap();
    }
    for subcommand in ["load", "compact"] {
        let mut command = Command::new(BIN);
        if subcommand == "compact" {
            command.arg("dataset");
        }
        command
            .args([
                subcommand,
                "--vocab-codec",
                "front",
                "--no-patterns",
                "--store",
            ])
            .arg(&db);
        if subcommand == "load" {
            command.arg(&input);
        }
        let out = command.output().unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{stderr}");
        assert!(
            stderr.contains("dataset index settings choose vocabulary codec fsst"),
            "{stderr}"
        );
        assert!(
            stderr.contains("dataset index settings enable predicate patterns"),
            "{stderr}"
        );
    }
}

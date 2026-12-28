//! Server-wide model settings and runtime secrets (spec C19 §11) with a server process:
//! a runtime layer and a runtime key that survive a restart and a SIGHUP that reads a
//! changed `--model-config`, `sparkles settings check` with `server.locked`, and a log
//! at TRACE that carries the audit records and never the key (A12). Stored keys are
//! sealed by default with a key the server generates, which `sparkles secrets unseal`
//! undoes offline.

use crate::common;

use serde_json::{Value as J, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::Command;
#[cfg(feature = "auth")]
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_sparkles");
const KEY: &str = "runtime-key-c19-a12-77";
const DECLARED_KEY: &str = "declared-key-c19-11";

/// A server started by the test, stopped when dropped.
struct Server {
    _child: common::ServerProcess,
    port: u16,
}

impl Server {
    fn start(data: &Path, extra: &[&str], log: &Path) -> Server {
        let (child, port) = common::ServerProcess::start(
            common::serve()
                .arg("--data-dir")
                .arg(data)
                .args(extra)
                .env_remove("SPARKLES_BACKUP_CONFIG")
                .env("RUST_LOG", "trace"),
            log,
        );
        let s = Server {
            _child: child,
            port,
        };
        let t0 = Instant::now();
        while s.call("GET", "/api/v1/server/ready", None).0 != 200 {
            assert!(
                t0.elapsed() < Duration::from_secs(30),
                "server did not start"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        s
    }

    fn call(&self, method: &str, path: &str, body: Option<J>) -> (u16, J) {
        let (status, bytes) = self.raw(method, path, body);
        (status, serde_json::from_str(&bytes).unwrap_or(J::Null))
    }

    fn raw(&self, method: &str, path: &str, body: Option<J>) -> (u16, String) {
        let Ok(mut c) = std::net::TcpStream::connect(("127.0.0.1", self.port)) else {
            return (0, String::new());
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
            return (0, String::new());
        }
        let Some((head, body)) = buf.split_once("\r\n\r\n") else {
            return (0, String::new());
        };
        let status = head
            .split(' ')
            .nth(1)
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        (status, body.to_owned())
    }

    #[cfg(unix)]
    fn hup(&self) {
        use rustix::process::{Pid, Signal, kill_process};
        kill_process(Pid::from_child(&self._child), Signal::HUP).unwrap();
    }
}

#[cfg(unix)]
fn eventually(f: impl Fn() -> bool) {
    let t0 = Instant::now();
    while !f() {
        assert!(t0.elapsed() < Duration::from_secs(10), "timed out");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn config_lock_and_served_openapi_follow_the_catalog() {
    let dir = tempfile::tempdir().unwrap();
    let s = Server::start(
        &dir.path().join("data"),
        &["--lock-config"],
        &dir.path().join("server.log"),
    );
    let (status, info) = s.call("GET", "/api/v1/server", None);
    assert_eq!(status, 200);
    assert_eq!(info["readOnly"], false);
    let config = &info["capabilities"]["config"];
    assert_eq!(config["lockConfig"], true);
    assert_eq!(config["locked"], info["locked"]);
    let (status, refusal) = s.call("PATCH", "/api/v1/server/settings/models", Some(json!({})));
    assert_eq!(status, 409, "{refusal}");
    assert_eq!(refusal["code"], "locked-by-config");
    assert_eq!(refusal["scope"], "models");
    assert_eq!(
        config["serverSettings"]["models"]["methods"]["PATCH"]["reason"]["code"],
        refusal["code"]
    );

    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/openapi.json");
    let mut expected: J = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(expected["info"]["version"], "0.0.0");
    expected["info"]["version"] = json!(env!("CARGO_PKG_VERSION"));
    for (format, rendered) in [
        ("json", sparkles_runtime::openapi::to_json(&expected)),
        ("yaml", sparkles_runtime::openapi::to_yaml(&expected)),
    ] {
        let (status, payload) = s.raw("GET", &format!("/api/v1/openapi.{format}"), None);
        assert_eq!(status, 200);
        assert!(
            payload == rendered,
            "served OpenAPI {format} differs from the published contract"
        );
    }
}

/// An OpenAI-protocol endpoint on a loopback port that answers every request and keeps
/// the `Authorization` header of each.
fn mock() -> (u16, Arc<Mutex<Vec<String>>>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let s = seen.clone();
    std::thread::spawn(move || {
        for c in l.incoming().flatten() {
            let mut r = BufReader::new(c.try_clone().unwrap());
            let mut auth = String::new();
            let mut len = 0usize;
            loop {
                let mut line = String::new();
                if r.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                let lower = line.to_ascii_lowercase();
                if let Some(v) = lower.strip_prefix("content-length:") {
                    len = v.trim().parse().unwrap_or(0);
                }
                if lower.starts_with("authorization:") {
                    auth = line["authorization:".len()..].trim().to_string();
                }
            }
            let mut body = vec![0; len];
            let _ = r.read_exact(&mut body);
            s.lock().unwrap().push(auth);
            let out = json!({
                "choices": [{ "message": { "role": "assistant", "content": "{\"answer\": \"ok\"}" }, "finish_reason": "stop" }],
                "usage": { "prompt_tokens": 10, "completion_tokens": 5 }
            })
            .to_string();
            let mut c = c;
            let _ = write!(
                c,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{out}",
                out.len()
            );
        }
    });
    (port, seen)
}

fn models(mock: u16, extra: bool) -> J {
    let mut providers = json!({
        "gw": {
            "kind": "openai", "endpoint": format!("http://127.0.0.1:{mock}/v1"),
            "apiKey": { "secret": "gw" }, "models": { "m": { "contextTokens": 4096 } }
        }
    });
    if extra {
        providers["second"] = json!({ "kind": "ollama", "endpoint": "http://127.0.0.1:9" });
    }
    json!({ "models": { "providers": providers, "roles": { "draft": [{ "provider": "gw", "model": "m" }] } } })
}

#[test]
fn server_settings_restart_reload_and_log() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let cfg = dir.path().join("models.json");
    let settings = dir.path().join("settings.json");
    let key_file = dir.path().join("gw.key");
    let log = dir.path().join("server.log");
    let (mock_port, seen) = mock();
    std::fs::write(&cfg, models(mock_port, false).to_string()).unwrap();
    std::fs::write(&key_file, DECLARED_KEY).unwrap();
    let check = |locked: J| {
        std::fs::write(
            &settings,
            json!({ "server": { "locked": locked } }).to_string(),
        )
        .unwrap();
        Command::new(BIN)
            .args(["config", "check"])
            .arg(&settings)
            .arg("--model-config")
            .arg(&cfg)
            .output()
            .unwrap()
    };
    // `settings check` with `server.locked`: a field a provider lacks fails, a provider
    // the configuration lacks is a warning
    let out = check(json!(["models.providers.gw.endpont"]));
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("no member"));
    let out = check(json!(["models.providers.nope.endpoint", "secrets.gw"]));
    assert!(out.status.success(), "{out:?}");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("warning") && err.contains("\"nope\""), "{err}");
    let out = check(json!(["models.providers.gw.endpoint"]));
    assert!(out.status.success(), "{out:?}");

    let secret = format!("gw=file:{}", key_file.display());
    let args = [
        "--model-config",
        cfg.to_str().unwrap(),
        "--model-secret",
        &secret,
        "--settings",
        settings.to_str().unwrap(),
        "--outbound-allow-private",
    ];
    let bearer = || seen.lock().unwrap().last().cloned().unwrap_or_default();
    let test = |s: &Server| {
        let (st, v) = s.call(
            "POST",
            "/api/v1/server/models/gw/test",
            Some(json!({ "model": "m" })),
        );
        assert_eq!(st, 200, "{v}");
        assert_eq!(v["ok"], true, "{v}");
    };

    let s = Server::start(&data, &args, &log);
    test(&s);
    assert_eq!(bearer(), format!("Bearer {DECLARED_KEY}"));
    // A13: the locked endpoint, then a role list and a budget
    let (st, v) = s.call(
        "PATCH",
        "/api/v1/server/settings/models",
        Some(json!({ "providers": { "gw": { "endpoint": "http://127.0.0.1:1/v1" } } })),
    );
    assert_eq!(st, 409, "{v}");
    let (st, v) = s.call(
        "PATCH",
        "/api/v1/server/settings/models",
        Some(json!({
            "providers": { "gw": { "budget": { "tokensPerDay": 100000 } } },
            "roles": { "summarize": [{ "provider": "gw", "model": "m" }] }
        })),
    );
    assert_eq!(st, 200, "{v}");
    let (st, _) = s.call(
        "PUT",
        "/api/v1/server/secrets/gw",
        Some(json!({ "value": KEY })),
    );
    assert_eq!(st, 204);
    test(&s);
    assert_eq!(bearer(), format!("Bearer {KEY}"));
    // sealed by default, with a key the server generated beside the data, in a build
    // with the backup feature, and plaintext in a build without it
    let stored = std::fs::read_to_string(data.join("secrets/gw")).unwrap();
    let generated = if cfg!(feature = "backup") {
        assert!(stored.starts_with("sparkles-sealed-secret/1 ") && !stored.contains(KEY));
        let generated = std::fs::read_to_string(data.join("secrets.key")).unwrap();
        assert_eq!(generated.trim().len(), 64);
        Some(generated)
    } else {
        assert_eq!(stored, KEY);
        assert!(!data.join("secrets.key").exists());
        None
    };
    drop(s);

    // a restart keeps the runtime layer and the key
    let s = Server::start(&data, &args, &log);
    let (_, v) = s.call("GET", "/api/v1/server/models", None);
    assert_eq!(v["roles"]["summarize"][0]["provider"], "gw", "{v}");
    assert_eq!(v["providers"][0]["apiKey"]["source"], "runtime", "{v}");
    test(&s);
    assert_eq!(bearer(), format!("Bearer {KEY}"));
    #[cfg(unix)]
    {
        // SIGHUP reads a changed --model-config under the runtime layer
        std::fs::write(&cfg, models(mock_port, true).to_string()).unwrap();
        s.hup();
        eventually(|| {
            let (_, v) = s.call("GET", "/api/v1/server/models", None);
            v["providers"]
                .as_array()
                .is_some_and(|p| p.iter().any(|p| p["name"] == "second"))
        });
        let (_, v) = s.call("GET", "/api/v1/server/settings/models", None);
        assert_eq!(
            v["effective"]["roles"]["summarize"][0]["provider"], "gw",
            "{v}"
        );
        assert_eq!(v["sources"]["providers.second.kind"], "declared", "{v}");
        assert_eq!(v["sources"]["providers.gw.endpoint"], "locked", "{v}");
    }
    // DELETE brings back the declared file
    let (st, _) = s.call("DELETE", "/api/v1/server/secrets/gw", None);
    assert_eq!(st, 204);
    test(&s);
    assert_eq!(bearer(), format!("Bearer {DECLARED_KEY}"));
    let (_, v) = s.call("GET", "/api/v1/server/secrets", None);
    assert_eq!(v["secrets"][0]["source"], "declared", "{v}");
    drop(s);

    // A12: the log has the audit records and never the key, nor the secrets key
    let text = std::fs::read_to_string(&log).unwrap();
    assert!(!text.contains(KEY), "the key is in the log");
    if let Some(generated) = &generated {
        assert!(
            !text.contains(generated.trim()),
            "the secrets key is in the log"
        );
        assert!(
            text.contains("generated the secrets key"),
            "no line about the key"
        );
    }
    assert!(
        !text.contains(DECLARED_KEY),
        "the declared key is in the log"
    );
    for event in ["server_settings_changed", "secret_set", "secret_removed"] {
        assert!(text.contains(event), "no {event} in the log");
    }
    assert!(
        text.contains("roles.summarize"),
        "the changed fields are not logged"
    );
}

/// The output of a CLI run.
#[cfg(feature = "auth")]
struct Out {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

#[cfg(feature = "auth")]
impl Out {
    fn ok(self) -> Out {
        assert_eq!(self.code, Some(0), "{}\n{}", self.stdout, self.stderr);
        self
    }

    fn json(&self) -> J {
        serde_json::from_str(&self.stdout)
            .unwrap_or_else(|e| panic!("{e}: {}\n{}", self.stdout, self.stderr))
    }
}

/// Run the CLI against `s` with `stdin` piped in, so that it is not a terminal.
#[cfg(feature = "auth")]
fn cli(s: &Server, home: &Path, args: &[&str], stdin: &str) -> Out {
    let mut c = Command::new(BIN);
    c.args(args)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_STATE_HOME", home.join("state"))
        .env("SPARKLES_SERVER", format!("http://127.0.0.1:{}", s.port))
        .env_remove("SPARKLES_TOKEN")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = c.spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    let o = child.wait_with_output().unwrap();
    Out {
        code: o.status.code(),
        stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
    }
}

/// The line of `out` whose first word is `field`.
#[cfg(feature = "auth")]
fn line(out: &str, field: &str) -> String {
    out.lines()
        .find(|l| l.split_whitespace().next() == Some(field))
        .unwrap_or_else(|| panic!("{field} in {out}"))
        .to_string()
}

/// `sparkles settings --global` on the `models` kind (a locked endpoint, a budget, a
/// role list that overrides the declared one, `diff` and `reset`) and `sparkles secrets
/// list|set|unset`, with a check that the key reaches neither the CLI's output nor the
/// server's log.
#[cfg(feature = "auth")]
#[test]
fn global_settings_and_secrets_commands() {
    const CLI_KEY: &str = "cli-runtime-key-c19-4321";
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let data = dir.path().join("data");
    let cfg = dir.path().join("models.json");
    let settings = dir.path().join("settings.json");
    let key_file = dir.path().join("gw.key");
    let log = dir.path().join("server.log");
    let (mock_port, seen) = mock();
    std::fs::write(&cfg, models(mock_port, false).to_string()).unwrap();
    std::fs::write(&key_file, DECLARED_KEY).unwrap();
    std::fs::write(
        &settings,
        json!({ "server": { "locked": ["models.providers.gw.endpoint"] } }).to_string(),
    )
    .unwrap();
    let secret = format!("gw=file:{}", key_file.display());
    let s = Server::start(
        &data,
        &[
            "--model-config",
            cfg.to_str().unwrap(),
            "--model-secret",
            &secret,
            "--settings",
            settings.to_str().unwrap(),
            "--outbound-allow-private",
        ],
        &log,
    );
    let mut outputs: Vec<String> = Vec::new();
    let mut run = |args: &[&str], stdin: &str| {
        let o = cli(&s, &home, args, stdin);
        outputs.push(format!("{}\n{}", o.stdout, o.stderr));
        o
    };

    // get --global: every field with its source, the lock among them
    let o = run(&["config", "show", "--scope", "server"], "").ok();
    assert!(o.stdout.starts_with("models on the server"), "{}", o.stdout);
    assert!(line(&o.stdout, "providers.gw.endpoint").contains("locked"));
    assert!(line(&o.stdout, "providers.gw.kind").contains("declared"));
    let j = run(
        &[
            "config", "show", "--scope", "server", "models", "--format", "json",
        ],
        "",
    )
    .ok()
    .json();
    assert_eq!(j["scope"], "server");
    assert_eq!(j["overrides"], json!([]));

    // set --global: a budget and a role list; the locked endpoint is refused
    let o = run(
        &[
            "config",
            "set",
            "--scope",
            "server",
            "models.providers.gw.budget.tokensPerDay=5000",
            r#"models.roles.draft=[{"provider":"gw","model":"m2"}]"#,
        ],
        "",
    )
    .ok();
    assert!(
        o.stdout
            .contains("models.providers.gw.budget.tokensPerDay = 5000  (runtime)"),
        "{}",
        o.stdout
    );
    let o = run(
        &[
            "config",
            "set",
            "--scope",
            "server",
            "models.providers.gw.endpoint=http://127.0.0.1:1/v1",
        ],
        "",
    );
    assert_eq!(o.code, Some(1));
    assert!(
        o.stderr.contains("locks providers.gw.endpoint"),
        "{}",
        o.stderr
    );
    // the role list now overrides the declared one, and get says so
    let o = run(&["config", "show", "--scope", "server", "models"], "").ok();
    let draft = line(&o.stdout, "roles.draft");
    assert!(
        draft.contains(r#"runtime, overrides declared [{"model":"m","provider":"gw"}]"#),
        "{draft}"
    );
    let o = run(
        &["config", "show", "--scope", "server", "--layer", "runtime"],
        "",
    )
    .ok();
    assert!(
        line(&o.stdout, "roles.draft").contains("(overrides declared"),
        "{}",
        o.stdout
    );
    // diff --global lists both changes
    let o = run(&["config", "diff", "--scope", "server"], "").ok();
    assert!(
        o.stdout.contains(
            r#"server models.roles.draft: runtime [{"model":"m2","provider":"gw"}], declared [{"model":"m","provider":"gw"}]"#
        ),
        "{}",
        o.stdout
    );
    assert!(
        o.stdout.contains(
            "server models.providers.gw.budget.tokensPerDay: runtime 5000, default unset"
        ),
        "{}",
        o.stdout
    );
    // reset --global says which value applies now
    let o = run(
        &[
            "config",
            "reset",
            "--yes",
            "--scope",
            "server",
            "models.roles.draft",
        ],
        "",
    )
    .ok();
    assert!(
        o.stdout.contains(
            r#"models.roles.draft on the server = [{"model":"m","provider":"gw"}], the declared value applies"#
        ),
        "{}",
        o.stdout
    );
    let o = run(
        &[
            "config",
            "reset",
            "--yes",
            "--scope",
            "server",
            "models.providers.gw.budget.tokensPerDay",
        ],
        "",
    )
    .ok();
    assert!(
        o.stdout.contains("= unset, the default applies"),
        "{}",
        o.stdout
    );
    // the dataset form names --global for a server-wide kind
    let o = run(&["config", "show", "--dataset", "models"], "");
    assert_eq!(o.code, Some(1));
    assert!(o.stderr.contains("--scope server"), "{}", o.stderr);

    // secrets: list, set from standard input, unset
    let o = run(&["server", "secrets", "list"], "").ok();
    let gw = line(&o.stdout, "gw");
    assert!(gw.contains("declared"), "{}", o.stdout);
    // a server without --secrets-key seals with a key it generates, and the list says
    // so, except in a build without the backup feature, which keeps plaintext
    if cfg!(feature = "backup") {
        assert!(o.stdout.contains("secrets.key"), "{}", o.stdout);
    } else {
        assert!(o.stdout.contains("kept unencrypted"), "{}", o.stdout);
    }
    let o = run(&["server", "secrets", "set", "gw"], &format!("{CLI_KEY}\n")).ok();
    assert!(
        o.stdout.contains("stored a runtime value for secret gw"),
        "{}",
        o.stdout
    );
    assert!(
        o.stdout
            .contains("the runtime value applies, in place of the declared source; used by gw"),
        "{}",
        o.stdout
    );
    let (st, v) = s.call(
        "POST",
        "/api/v1/server/models/gw/test",
        Some(json!({ "model": "m" })),
    );
    assert_eq!(st, 200, "{v}");
    assert_eq!(
        seen.lock().unwrap().last().cloned().unwrap_or_default(),
        format!("Bearer {CLI_KEY}")
    );
    let j = run(&["server", "secrets", "list", "--format", "json"], "")
        .ok()
        .json();
    if cfg!(feature = "backup") {
        assert_eq!(j["storage"], "sealed", "{j}");
        assert_eq!(j["keySource"], "generated", "{j}");
    } else {
        assert_eq!(j["storage"], "plaintext", "{j}");
        assert_eq!(j["keySource"], J::Null, "{j}");
    }
    let gw = &j["secrets"][0];
    assert_eq!(gw["source"], "runtime", "{j}");
    assert!(gw["setAt"].is_string(), "{j}");
    assert_eq!(gw["overridden"], false);
    assert_eq!(gw["providers"], json!(["gw"]));
    let o = run(&["server", "secrets", "list"], "").ok();
    assert!(
        line(&o.stdout, "gw").contains("overrides the declared source"),
        "{}",
        o.stdout
    );
    // an empty value and a bad name are refused before anything is sent
    let o = run(&["server", "secrets", "set", "gw"], "\n");
    assert_eq!(o.code, Some(1));
    assert!(o.stderr.contains("no value"), "{}", o.stderr);
    let o = run(&["server", "secrets", "set", ".bad"], "x\n");
    assert_eq!(o.code, Some(1));
    let o = run(&["server", "secrets", "unset", "--yes", "gw"], "").ok();
    assert!(
        o.stdout.contains("the declared source applies; used by gw"),
        "{}",
        o.stdout
    );
    let (_, v) = s.call("GET", "/api/v1/server/secrets", None);
    assert_eq!(v["secrets"][0]["source"], "declared", "{v}");
    drop(s);

    // the key is in no output of the CLI and not in the server's log
    for out in &outputs {
        assert!(
            !out.contains(CLI_KEY),
            "the key is in the CLI's output: {out}"
        );
    }
    let text = std::fs::read_to_string(&log).unwrap();
    assert!(!text.contains(CLI_KEY), "the key is in the server's log");
    assert!(text.contains("secret_set"), "no secret_set in the log");
}

/// `sparkles settings set --global --preset NAME PROVIDER [FIELD=VALUE…]` adds a
/// provider from a preset with the assignments in place of the preset's fields, refuses
/// a provider that exists and an unknown preset, and a provider with certificate checks
/// off is reported as unverified and logged with a warning (spec C19 §11.5, §11.6).
#[cfg(feature = "auth")]
#[test]
fn provider_presets_and_insecure_warning() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let cfg = dir.path().join("models.json");
    let log = dir.path().join("server.log");
    std::fs::write(&cfg, models(9, false).to_string()).unwrap();
    let s = Server::start(
        &dir.path().join("data"),
        &["--model-config", cfg.to_str().unwrap()],
        &log,
    );
    let run = |args: &[&str]| cli(&s, &home, args, "");
    let provider = |name: &str| {
        let (_, v) = s.call("GET", "/api/v1/server/settings/models", None);
        v["effective"]["providers"][name].clone()
    };

    let o = run(&[
        "config",
        "set",
        "--scope",
        "server",
        "--preset",
        "anthropic",
        "claude",
    ])
    .ok();
    assert!(
        o.stdout
            .contains("added provider claude from preset anthropic"),
        "{}",
        o.stdout
    );
    assert!(
        o.stdout.contains("sparkles secrets set anthropic"),
        "{}",
        o.stdout
    );
    assert_eq!(
        provider("claude"),
        json!({
            "kind": "anthropic", "endpoint": "https://api.anthropic.com",
            "apiKey": { "secret": "anthropic" },
            "models": { "claude-sonnet-5-5": {
                "structuredOutput": "auto", "contextTokens": 200000, "maxOutputTokens": 4096,
                "reasoningEffort": "medium"
            } }
        })
    );
    // the assignments replace the preset's fields
    run(&[
        "config",
        "set",
        "--scope",
        "server",
        "--preset",
        "openai",
        "oai",
        "endpoint=https://proxy.example/v1",
        "apiKey.secret=team-key",
        r#"models={"gpt-x":{"contextTokens":32768}}"#,
    ])
    .ok();
    assert_eq!(
        provider("oai"),
        json!({
            "kind": "openai", "endpoint": "https://proxy.example/v1",
            "promptCaching": { "enabled": true },
            "apiKey": { "secret": "team-key" }, "models": { "gpt-x": { "contextTokens": 32768 } }
        })
    );
    let j = run(&[
        "config", "set", "--scope", "server", "--preset", "ollama", "local", "--format", "json",
    ])
    .ok()
    .json();
    assert_eq!(
        j["kinds"]["models"]["effective"]["providers"]["local"]["endpoint"],
        "http://127.0.0.1:11434"
    );
    assert!(
        j["kinds"]["models"]["effective"]["providers"]["local"]
            .get("apiKey")
            .is_none()
    );

    // refusals: a provider that exists, an unknown preset, tls on http, no --global
    let o = run(&[
        "config",
        "set",
        "--scope",
        "server",
        "--preset",
        "anthropic",
        "claude",
    ]);
    assert_eq!(o.code, Some(1));
    assert!(
        o.stderr.contains("a provider named claude exists"),
        "{}",
        o.stderr
    );
    let o = run(&[
        "config", "set", "--scope", "server", "--preset", "gateway", "gw2",
    ]);
    assert_eq!(o.code, Some(1));
    assert!(o.stderr.contains("no preset named"), "{}", o.stderr);
    let o = run(&[
        "config",
        "set",
        "--scope",
        "server",
        "--preset",
        "ollama",
        "local2",
        "tls.insecureSkipVerify=true",
    ]);
    assert_eq!(o.code, Some(1));
    assert!(o.stderr.contains("https endpoints only"), "{}", o.stderr);
    assert_eq!(provider("local2"), J::Null);
    let o = run(&["config", "set", "--preset", "ollama", "x"]);
    assert_eq!(o.code, Some(2), "{}", o.stderr);

    // certificate checks off: unverified in GET /api/v1/server/models, and a warning in the log
    run(&[
        "config",
        "set",
        "--scope",
        "server",
        "models.providers.oai.tls.insecureSkipVerify=true",
    ])
    .ok();
    let (_, v) = s.call("GET", "/api/v1/server/models", None);
    let oai = v["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "oai")
        .cloned()
        .unwrap();
    assert_eq!(oai["unverified"], true, "{v}");
    assert_eq!(oai["tls"]["verification"], "off", "{v}");
    let text = std::fs::read_to_string(&log).unwrap();
    assert!(
        text.contains("provider oai: tls.insecureSkipVerify is on"),
        "no warning in the log"
    );
}

/// `serve --secrets-key none` stores plaintext, a later start without the option seals
/// those values with a generated key, and `sparkles secrets unseal --data` writes them
/// back as plaintext once the server has stopped, refusing while it runs.
#[cfg(feature = "backup")]
#[test]
fn secrets_key_none_and_unseal() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let cfg = dir.path().join("models.json");
    let log = dir.path().join("server.log");
    let (mock_port, seen) = mock();
    std::fs::write(&cfg, models(mock_port, false).to_string()).unwrap();
    let args = [
        "--model-config",
        cfg.to_str().unwrap(),
        "--outbound-allow-private",
    ];
    let gw = data.join("secrets/gw");
    let test = |s: &Server| {
        let (st, v) = s.call(
            "POST",
            "/api/v1/server/models/gw/test",
            Some(json!({ "model": "m" })),
        );
        assert_eq!(st, 200, "{v}");
        assert_eq!(
            seen.lock().unwrap().last().cloned().unwrap_or_default(),
            format!("Bearer {KEY}")
        );
    };

    // --secrets-key none: plaintext, as releases before sealing kept it
    let mut none = args.to_vec();
    none.extend(["--secrets-key", "none"]);
    let s = Server::start(&data, &none, &log);
    let (st, _) = s.call(
        "PUT",
        "/api/v1/server/secrets/gw",
        Some(json!({ "value": KEY })),
    );
    assert_eq!(st, 204);
    let (_, v) = s.call("GET", "/api/v1/server/secrets", None);
    assert_eq!(v["storage"], "plaintext", "{v}");
    assert_eq!(std::fs::read_to_string(&gw).unwrap(), KEY);
    assert!(!data.join("secrets.key").exists());
    drop(s);

    // the default seals them at the start with a generated key
    let s = Server::start(&data, &args, &log);
    let stored = std::fs::read_to_string(&gw).unwrap();
    assert!(stored.starts_with("sparkles-sealed-secret/1 "), "{stored}");
    test(&s);
    let unseal = || {
        Command::new(BIN)
            .args(["server", "secrets", "unseal", "--data-dir"])
            .arg(&data)
            .env_remove("SPARKLES_SECRETS_KEY")
            .output()
            .unwrap()
    };
    // a running server holds the catalog lock
    let out = unseal();
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("stop the server"),
        "{out:?}"
    );
    drop(s);
    let out = unseal();
    assert!(out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stdout).contains("wrote 1 sealed value"));
    assert_eq!(std::fs::read_to_string(&gw).unwrap(), KEY);

    // a server that does not seal reads them again
    let s = Server::start(&data, &none, &log);
    test(&s);
    drop(s);
    let text = std::fs::read_to_string(&log).unwrap();
    assert!(!text.contains(KEY), "the key is in the log");
}

/// An offline command source can contain the key itself, so successful rekey guidance
/// must not echo that source or the bytes it produces.
#[cfg(all(feature = "backup", unix))]
#[test]
fn rekey_guidance_never_echoes_a_command_key_source() {
    use std::os::unix::fs::PermissionsExt;
    let t = tempfile::tempdir().unwrap();
    let data = t.path().join("data");
    let secrets = data.join("secrets");
    std::fs::create_dir_all(&secrets).unwrap();
    std::fs::set_permissions(&secrets, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(secrets.join("a"), "offline-runtime-value").unwrap();
    let key_hex = "9a".repeat(32);
    let printf = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|dir| dir.join("printf"))
        .find(|path| path.is_absolute() && path.is_file())
        .expect("an absolute printf executable on PATH");
    let source = format!("command:{}", json!([printf, "%s", key_hex]));
    let output = Command::new(BIN)
        .args(["server", "secrets", "rekey", "--data-dir"])
        .arg(&data)
        .args(["--new-key", &source])
        .env_remove("SPARKLES_BACKUP_CONFIG")
        .env_remove("SPARKLES_SECRETS_KEY")
        .env_remove("CREDENTIALS_DIRECTORY")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stored = std::fs::read(secrets.join("a")).unwrap();
    let sealer = sparkles_backup::SecretSealer::from_key(zeroize::Zeroizing::new([0x9a; 32]));
    assert_eq!(
        &*sealer.open("a", &stored).unwrap(),
        b"offline-runtime-value"
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    for text in [&stdout, &stderr] {
        assert!(!text.contains(&key_hex), "command key leaked to CLI output");
        assert!(
            !text.contains(&source),
            "command source leaked to CLI output"
        );
    }
    assert!(stdout.contains("--secrets-key and the same new key source"));
    assert!(stdout.contains("sealed 1 value(s)"));
    // The same command source opens the value through the supported offline CLI.
    let opened = Command::new(BIN)
        .args(["server", "secrets", "unseal", "--data-dir"])
        .arg(&data)
        .args(["--secrets-key", &source])
        .env_remove("SPARKLES_BACKUP_CONFIG")
        .env_remove("SPARKLES_SECRETS_KEY")
        .env_remove("CREDENTIALS_DIRECTORY")
        .output()
        .unwrap();
    assert!(
        opened.status.success(),
        "{}",
        String::from_utf8_lossy(&opened.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(secrets.join("a")).unwrap(),
        "offline-runtime-value"
    );
}

#[cfg(all(feature = "backup", unix))]
#[test]
fn online_ring_rotation_and_recovery_kit() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    let log = root.path().join("server.log");
    let file = root.path().join("ring.json");
    let source = format!("ring-file:{}", file.display());
    let a = "ab".repeat(32);
    let b = "cd".repeat(32);
    let ring = |keys: J| {
        let tmp = root.path().join("replacement");
        fs::write(&tmp, json!({"format":1,"keys":keys}).to_string()).unwrap();
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o440)).unwrap();
        fs::rename(tmp, &file).unwrap();
    };
    ring(json!([a]));
    let server = Server::start(&data, &["--secrets-key", &source, "--watch-config"], &log);
    let status = || server.call("GET", "/api/v1/server/secrets", None).1;
    let wait = |field: &str, expected: J| {
        let start = Instant::now();
        loop {
            let state = status();
            if state[field] == expected {
                return state;
            }
            assert!(start.elapsed() < Duration::from_secs(25), "{state}");
            std::thread::sleep(Duration::from_millis(100));
        }
    };
    let uri = "/api/v1/server/secrets/rotate";
    assert_eq!(server.call("PUT", uri, Some(json!({"value":KEY}))).0, 204);
    let first = status()["activeKeyId"].clone();
    let secret = data.join("secrets/rotate");
    let original = fs::read(&secret).unwrap();
    ring(json!([b]));
    server.hup();
    assert_eq!(wait("keyReloadRejected", json!(true))["activeKeyId"], first);
    assert_eq!(server.call("POST", uri, None).0, 409);
    ring(json!([b, a]));
    let state = wait("staleKeyCount", json!(1));
    assert_eq!(state["ringKeyIds"][1], first);
    assert_ne!(state["activeKeyId"], first);
    assert_eq!(state["keyReloadRejected"], false);
    assert_eq!(state["recoveryKit"]["recommended"], false);
    assert_eq!(
        server.call("POST", uri, None),
        (200, json!({"rotated":1,"staleKeyCount":0}))
    );
    assert_ne!(fs::read(&secret).unwrap(), original);
    assert_eq!(server.call("POST", uri, None).1["rotated"], 0);
    assert_eq!(status()["staleKeyCount"], 0);

    // The CLI must use the accepted generation even if the mount changes,
    // or a generated key is still present from an earlier deployment.
    fs::write(data.join("secrets.key"), "ef".repeat(32)).unwrap();
    fs::set_permissions(data.join("secrets.key"), fs::Permissions::from_mode(0o400)).unwrap();
    let backup = data.join("backup");
    fs::create_dir_all(&backup).unwrap();
    let repositories = json!({
        "version": 1,
        "repositories": [{
            "name": "archive", "type": "s3", "bucket": "bucket", "prefix": "historical",
            "endpoint": "https://kit-user:kit-password@archive.example/base?signature=kit-token#kit-fragment"
        }]
    });
    fs::write(backup.join("repositories.json"), repositories.to_string()).unwrap();
    let out = root.path().join("kit");
    let result = Command::new(BIN)
        .args(["server", "secrets", "rekey", "--recovery-kit", "--data-dir"])
        .arg(&data)
        .arg("--output")
        .arg(&out)
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    let kit = fs::read_to_string(&out).unwrap();
    let doc: J = serde_json::from_str(&kit).unwrap();
    assert_eq!(doc["keySource"], "ring-file");
    assert_eq!(doc["activeKeyId"], state["activeKeyId"]);
    assert_eq!(doc["ringKeyIds"], state["ringKeyIds"]);
    assert!(doc.get("generatedKeyHex").is_none());
    assert_eq!(
        doc["repositories"],
        json!(["https://archive.example/base", "s3://bucket/historical"])
    );
    for content in [kit, status().to_string(), fs::read_to_string(&log).unwrap()] {
        for forbidden in [&a, &b, &"ef".repeat(32), KEY] {
            assert!(!content.contains(forbidden));
        }
    }
    assert_eq!(server.call("DELETE", uri, None).0, 204);
    assert!(!secret.exists());
}

#[cfg(all(feature = "backup", unix))]
#[test]
fn generated_recovery_kit_is_private_exclusive_and_online() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    let log = root.path().join("server.log");
    sparkles::Catalog::open(&data, Default::default())
        .unwrap()
        .create("kitdata", &Default::default())
        .unwrap();
    let s = Server::start(&data, &[], &log);
    assert_eq!(
        s.call(
            "PUT",
            "/api/v1/server/secrets/gw",
            Some(json!({"value":KEY}))
        )
        .0,
        204
    );
    let key = std::fs::read_to_string(data.join("secrets.key")).unwrap();
    let status = s.call("GET", "/api/v1/server/secrets", None).1;
    assert_eq!(status["recoveryKit"]["recommended"], true);
    assert_eq!(
        status["activeKeyId"],
        status["recoveryKit"]["acknowledgementFingerprint"]
    );
    assert!(!status.to_string().contains(key.trim()));
    let kit = |out: &Path| {
        Command::new(BIN)
            .args(["server", "secrets", "rekey", "--recovery-kit", "--data-dir"])
            .arg(&data)
            .arg("--output")
            .arg(out)
            .output()
            .unwrap()
    };
    let path = root.path().join("recovery.json");
    let result = kit(&path);
    assert!(result.status.success(), "{result:?}");
    assert!(result.stdout.is_empty());
    assert!(!String::from_utf8_lossy(&result.stderr).contains(key.trim()));
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let doc: J = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(doc["format"], 1);
    assert_eq!(doc["activeKeyId"], status["activeKeyId"]);
    assert_eq!(doc["generatedKeyHex"], key.trim());
    assert_eq!(doc["datasets"], json!(["kitdata"]));
    assert!(!kit(&path).status.success());
    assert!(!kit(&data.join("bad")).status.success());
    assert_eq!(s.call("GET", "/api/v1/server/ready", None).0, 200);
    let logged = std::fs::read_to_string(&log).unwrap();
    assert!(logged.contains("recovery-kit") && !logged.contains(key.trim()));
}

#[cfg(all(feature = "backup", unix))]
#[test]
fn generated_recovery_inventory_can_be_retried_without_another_secret_edit() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    let server = Server::start(&data, &[], &root.path().join("server.log"));
    let blocked = data.join("secrets-recovery.json");
    std::fs::create_dir(&blocked).unwrap();
    let secret = data.join("secrets/gw");
    let status = || server.call("GET", "/api/v1/server/secrets", None).1;
    let out = root.path().join("kit");
    let kit = || {
        Command::new(BIN)
            .args(["server", "secrets", "rekey", "--recovery-kit", "--data-dir"])
            .arg(&data)
            .arg("--output")
            .arg(&out)
            .output()
            .unwrap()
    };
    assert_eq!(
        server
            .call(
                "PUT",
                "/api/v1/server/secrets/gw",
                Some(json!({"value":KEY}))
            )
            .0,
        204
    );
    let before = std::fs::read(&secret).unwrap();
    let failed = status();
    assert_eq!(failed["recoveryKit"]["ready"], false);
    assert_eq!(failed["recoveryKit"]["recommended"], true);
    assert!(!kit().status.success());
    assert!(!out.exists());
    let rotate = || server.call("POST", "/api/v1/server/secrets/rotate", None);
    assert_eq!(rotate().0, 500);
    std::fs::remove_dir(blocked).unwrap();
    assert_eq!(rotate().1["rotated"], 0);
    assert_eq!(status()["recoveryKit"]["ready"], true);
    assert_eq!(std::fs::read(secret).unwrap(), before);
    assert!(kit().status.success());
    let doc: J = serde_json::from_slice(&std::fs::read(out).unwrap()).unwrap();
    assert_eq!(doc["activeKeyId"], failed["activeKeyId"]);
}

#[cfg(all(feature = "backup", unix))]
#[test]
fn relative_file_source_watches_the_resolved_file() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir_in(".").unwrap();
    let path = root.path().join("external.key");
    std::fs::write(&path, "ab".repeat(32)).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let relative = path
        .strip_prefix(std::env::current_dir().unwrap())
        .unwrap_or(&path);
    assert!(relative.is_relative());
    let source = format!("file:{}", relative.display());
    let server = Server::start(
        &root.path().join("data"),
        &["--secrets-key", &source, "--watch-config"],
        &root.path().join("server.log"),
    );
    let active = || server.call("GET", "/api/v1/server/secrets", None).1["activeKeyId"].clone();
    let first = active();
    assert!(first.is_string());
    std::fs::write(&path, "cd".repeat(32)).unwrap();
    eventually(|| {
        let next = active();
        next.is_string() && next != first
    });
}

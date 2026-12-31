//! The `sparkles` command line against a real server with authentication: offline
//! helpers, `auth login` (device and browser), status, tokens, logout, and the remote
//! `query`, `update` and `load`.

use crate::common::{self, stderr, stdout};

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

fn sparkles(home: &Path) -> Command {
    let mut c = common::cli();
    c.env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env(
            "DBUS_SESSION_BUS_ADDRESS",
            format!("unix:path={}/missing", home.display()),
        )
        .env_remove("SPARKLES_SERVER")
        .env_remove("SPARKLES_TOKEN")
        .env_remove("BROWSER")
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("SSH_CONNECTION")
        .env_remove("SSH_TTY");
    c
}

fn run(c: &mut Command) -> Output {
    c.output().unwrap()
}

fn hash_password(home: &Path, pw: &str) -> String {
    let mut child = sparkles(home)
        .args(["auth", "config", "hash"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(child.stdin.take().unwrap(), "{pw}").unwrap();
    let o = child.wait_with_output().unwrap();
    assert!(o.status.success());
    stdout(&o).trim().to_string()
}

/// A server on 127.0.0.1 with datasets `wiki` and `secret`; alice (password
/// `alice-pw`) administers everything.
struct Server {
    _child: common::ServerProcess,
    url: String,
    home: tempfile::TempDir,
}

fn start() -> Server {
    let home = tempfile::tempdir().unwrap();
    let hash = hash_password(home.path(), "alice-pw");
    let cfg = home.path().join("auth.toml");
    std::fs::write(
        &cfg,
        format!(
            "version = 1\n[[users]]\nname = \"alice\"\npassword = \"{hash}\"\nserver = [\"server-admin\"]\n"
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let (child, port) = common::ServerProcess::start(
        common::serve()
            .args(["--mem", "wiki", "--mem", "secret"])
            .arg("--data-dir")
            .arg(home.path().join("data"))
            .arg("--auth-config")
            .arg(&cfg),
        &home.path().join("server.log"),
    );
    let url = format!("http://127.0.0.1:{port}");
    let t0 = Instant::now();
    while reqwest::blocking::get(format!("{url}/api/v1/server/ready"))
        .map_or(true, |r| !r.status().is_success())
    {
        assert!(
            t0.elapsed() < Duration::from_secs(30),
            "server did not start"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    Server {
        _child: child,
        url,
        home,
    }
}

/// A browser session of alice: cookie header and CSRF token.
fn alice_session(url: &str) -> (String, String) {
    let c = reqwest::blocking::Client::new();
    let r = c
        .post(format!("{url}/api/v1/auth/login"))
        .header("content-type", "application/json")
        .body(r#"{"user":"alice","password":"alice-pw"}"#)
        .send()
        .unwrap();
    assert_eq!(r.status().as_u16(), 204);
    let set = r.headers()["set-cookie"].to_str().unwrap();
    let cookie = set.split(';').next().unwrap().to_string();
    let who: serde_json::Value = serde_json::from_slice(
        &c.get(format!("{url}/api/v1/auth/me"))
            .header("cookie", &cookie)
            .send()
            .unwrap()
            .bytes()
            .unwrap(),
    )
    .unwrap();
    (cookie, who["csrfToken"].as_str().unwrap().to_string())
}

fn approve_device(url: &str, code: &str) {
    let (cookie, csrf) = alice_session(url);
    let r = reqwest::blocking::Client::new()
        .post(format!("{url}/api/v1/auth/device/{code}/approve"))
        .header("cookie", cookie)
        .header("x-sparkles-csrf", csrf)
        .header("content-type", "application/json")
        .body(r#"{"name":"laptop"}"#)
        .send()
        .unwrap();
    assert_eq!(r.status().as_u16(), 200, "{:?}", r.text());
}

fn credentials(home: &Path) -> PathBuf {
    home.join("config/sparkles/logins.json")
}

#[test]
fn offline_commands() {
    let home = tempfile::tempdir().unwrap();
    let h = hash_password(home.path(), "pw");
    let re = regex::Regex::new(
        r"^\$argon2id\$v=19\$m=19456,t=2,p=1\$[A-Za-z0-9+/]{22}\$[A-Za-z0-9+/]{43}$",
    )
    .unwrap();
    assert!(re.is_match(&h), "{h}");

    let o =
        run(sparkles(home.path()).args(["auth", "token", "create", "--offline", "--name", "x"]));
    assert!(o.status.success());
    let token = stdout(&o).trim().to_string();
    assert!(
        regex::Regex::new(r"^spk_[A-Za-z0-9_-]{43}$")
            .unwrap()
            .is_match(&token)
    );
    let mut child = sparkles(home.path())
        .args(["auth", "config", "hash", "--token"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(child.stdin.take().unwrap(), "{token}").unwrap();
    let hashed = stdout(&child.wait_with_output().unwrap())
        .trim()
        .to_string();
    assert!(
        stderr(&o).contains(&format!("hash = \"{hashed}\"")),
        "{}",
        stderr(&o)
    );

    let bad = home.path().join("bad.toml");
    std::fs::write(&bad, "version = 1\n[[users]]\nname = \"a\"\ndataset = {}\n").unwrap();
    let o = run(sparkles(home.path())
        .args(["auth", "config", "check", "--config"])
        .arg(&bad));
    assert_eq!(o.status.code(), Some(1));
    let e = stderr(&o);
    assert!(
        e.contains("dataset") && e.contains("line 4") && e.contains("column"),
        "{e}"
    );

    let o = run(sparkles(home.path())
        .args(["serve", "--port", "0", "--auth-config"])
        .arg(home.path().join("missing.toml"))
        .arg("--data-dir")
        .arg(home.path().join("data")));
    assert_eq!(o.status.code(), Some(1));
    assert!(stderr(&o).contains("missing.toml"), "{}", stderr(&o));
}

#[test]
fn device_login_status_tokens_and_logout() {
    let s = start();
    let mut child = sparkles(s.home.path())
        .args(["auth", "login", "--device", "--server", &s.url])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut err = BufReader::new(child.stderr.take().unwrap());
    let re = regex::Regex::new(r"confirm the code ([A-Z2-9]{4}-[A-Z2-9]{4})").unwrap();
    let mut code = None;
    for line in (&mut err).lines() {
        let line = line.unwrap();
        if let Some(c) = re.captures(&line) {
            code = Some(c[1].to_string());
            break;
        }
    }
    // Login reports the storage class after approval. Keep the pipe open
    // and pass it back to wait_with_output for the rest of the exchange.
    child.stderr = Some(err.into_inner());
    approve_device(&s.url, &code.expect("no user code printed"));
    let o = child.wait_with_output().unwrap();
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(stderr(&o).contains("Login storage: "));
    assert!(!stderr(&o).contains("spk_"));
    assert!(
        stdout(&o).contains(&format!("Logged in to {} as user:alice", s.url)),
        "{}",
        stdout(&o)
    );
    let creds = credentials(s.home.path());
    let text = std::fs::read_to_string(&creds).unwrap();
    assert!(!text.contains("spk_") && text.contains("tok_"), "{text}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&creds), 0o600);
        assert_eq!(mode(creds.parent().unwrap()), 0o700);
    }

    let st = run(sparkles(s.home.path()).args(["auth", "status"]));
    let out = stdout(&st);
    assert!(
        out.contains("principal  user:alice") && out.contains("token      tok_"),
        "{out}"
    );
    assert!(out.contains("(default)"), "{out}");

    // An edit must not silently publish a private query, even for an administrator.
    let saved = |args: &[&str]| {
        let o = run(sparkles(s.home.path())
            .current_dir(s.home.path())
            .args(["graph", "stored"])
            .args(args)
            .args(["--server", &s.url, "--dataset", "wiki"]));
        assert!(o.status.success(), "{args:?}: {}", stderr(&o));
        serde_json::from_str::<serde_json::Value>(&stdout(&o)).unwrap()
    };
    let write = |text: &str| std::fs::write(s.home.path().join("definition.json"), text).unwrap();
    write(r#"{"query":"ASK {}","visibility":"private"}"#);
    let initial = saved(&["put", "secret", "--definition", "definition.json"]);
    assert_eq!(initial["visibility"], "private");
    let owner = initial["owner"].as_str().unwrap();
    std::fs::write(s.home.path().join("q.rq"), "SELECT * WHERE {}").unwrap();
    let edit = saved(&["put", "secret", "--owner", owner, "--query", "q.rq"]);
    assert_eq!(edit["visibility"], "private");
    assert_eq!(edit["owner"], owner);
    write(r#"{"query":"ASK { ?s ?p ?o }"}"#);
    let implicit = saved(&["put", "secret", "--definition", "definition.json"]);
    assert_eq!(implicit["visibility"], "private");
    let named = saved(&[
        "put",
        "secret",
        "--owner",
        owner,
        "--definition",
        "definition.json",
    ]);
    assert_eq!(named["visibility"], "private");
    write(r#"{"query":"ASK {}","visibility":"dataset"}"#);
    let published = saved(&[
        "put",
        "secret",
        "--owner",
        owner,
        "--definition",
        "definition.json",
    ]);
    assert!(published.get("owner").is_none());

    // A verified owner advertises only the normal server URL. Discovery
    // works across config roots, and never consumes the saved login itself.
    let busy = run(sparkles(s.home.path())
        .arg("query")
        .arg("--data-dir")
        .arg(s.home.path().join("data"))
        .args(["--dataset", "wiki", "ASK {}"]));
    assert!(!busy.status.success());
    assert!(
        stderr(&busy).contains(&format!("--server {}", s.url)),
        "{}",
        stderr(&busy)
    );
    assert!(!stderr(&busy).contains("@desktop/"));
    // remote client
    let q = run(sparkles(s.home.path()).args([
        "query",
        "--server",
        &s.url,
        "--dataset",
        "wiki",
        "--format",
        "json",
        "ASK { ?s ?p ?o }",
    ]));
    assert!(q.status.success(), "{}", stderr(&q));
    assert!(stdout(&q).contains("\"boolean\":false"), "{}", stdout(&q));
    let u = run(sparkles(s.home.path()).args([
        "update",
        "--server",
        &s.url,
        "--dataset",
        "wiki",
        "INSERT DATA { <urn:a> <urn:b> <urn:c> }",
    ]));
    assert!(u.status.success(), "{}", stderr(&u));
    let q = run(sparkles(s.home.path()).args([
        "query",
        "--server",
        &s.url,
        "--dataset",
        "wiki",
        "--format",
        "json",
        "ASK { ?s ?p ?o }",
    ]));
    assert!(stdout(&q).contains("\"boolean\":true"), "{}", stdout(&q));
    // DESCRIBE options travel as request parameters: scbd adds the incoming triple
    let u = run(sparkles(s.home.path()).args([
        "update",
        "--server",
        &s.url,
        "--dataset",
        "wiki",
        "INSERT DATA { <urn:z> <urn:p> <urn:a> }",
    ]));
    assert!(u.status.success(), "{}", stderr(&u));
    let describe = |extra: &[&str]| {
        let mut args = vec![
            "query",
            "--server",
            &s.url,
            "--dataset",
            "wiki",
            "--format",
            "nt",
        ];
        args.extend_from_slice(extra);
        args.push("DESCRIBE <urn:a>");
        let d = run(sparkles(s.home.path()).args(&args));
        assert!(d.status.success(), "{}", stderr(&d));
        stdout(&d)
    };
    assert!(!describe(&[]).contains("<urn:z>"));
    let both = describe(&["--describe", "scbd"]);
    assert!(
        both.contains("<urn:z> <urn:p> <urn:a>") && both.contains("<urn:a> <urn:b> <urn:c>"),
        "{both}"
    );
    let one = describe(&["--describe", "scbd", "--describe-max-triples", "1"]);
    assert_eq!(one.lines().count(), 1, "{one}");
    let gz = s.home.path().join("data.ttl.gz");
    let mut enc = flate2::write::GzEncoder::new(
        std::fs::File::create(&gz).unwrap(),
        flate2::Compression::default(),
    );
    enc.write_all(b"<urn:x> <urn:y> 1, 2, 3 .\n").unwrap();
    enc.finish().unwrap();
    let l = run(sparkles(s.home.path())
        .args(["load", "--server", &s.url, "--dataset", "wiki"])
        .arg(&gz));
    assert!(l.status.success(), "{}", stderr(&l));
    assert!(stdout(&l).is_empty());
    assert!(stderr(&l).contains("loaded 3 quads"), "{}", stderr(&l));
    let bad = run(sparkles(s.home.path()).env("SPARKLES_TOKEN", "bad").args([
        "query",
        "--server",
        &s.url,
        "--dataset",
        "wiki",
        "ASK {}",
    ]));
    assert_eq!(bad.status.code(), Some(1));
    assert!(
        stderr(&bad).contains(&format!(
            "not logged in to {} (run: sparkles auth login --server {})",
            s.url, s.url
        )),
        "{}",
        stderr(&bad)
    );
    let nope = run(sparkles(s.home.path()).args([
        "query",
        "--server",
        &s.url,
        "--dataset",
        "nope",
        "ASK {}",
    ]));
    assert_eq!(nope.status.code(), Some(1));
    assert!(stderr(&nope).contains("no such dataset: /nope (or no access)"));
    let plain = run(sparkles(s.home.path()).args([
        "query",
        "--server",
        "http://example.org",
        "--dataset",
        "wiki",
        "ASK {}",
    ]));
    assert_eq!(plain.status.code(), Some(1));
    assert!(
        stderr(&plain).contains("--insecure-http"),
        "{}",
        stderr(&plain)
    );

    // tokens
    let c = run(sparkles(s.home.path()).args([
        "auth",
        "token",
        "create",
        "--name",
        "ci",
        "--dataset",
        "wiki=read",
        "--expires",
        "7d",
    ]));
    assert!(c.status.success(), "{}", stderr(&c));
    let ci = stdout(&c).trim().to_string();
    assert!(ci.starts_with("spk_") && !ci.contains('\n'));
    let id = stderr(&c).split_whitespace().nth(1).unwrap().to_string();
    let l = run(sparkles(s.home.path()).args(["auth", "token", "list"]));
    assert!(
        stdout(&l).contains(&id) && stdout(&l).contains("wiki=read"),
        "{}",
        stdout(&l)
    );
    let r = run(sparkles(s.home.path()).args(["auth", "token", "revoke", "--yes", &id]));
    assert!(r.status.success(), "{}", stderr(&r));
    let gone = run(sparkles(s.home.path()).env("SPARKLES_TOKEN", &ci).args([
        "query",
        "--server",
        &s.url,
        "--dataset",
        "wiki",
        "ASK {}",
    ]));
    assert_eq!(gone.status.code(), Some(1));

    // logout revokes the stored token
    let snapshot = sparkles_client::credentials::Credentials::load_from(
        &creds.with_file_name("credentials.toml"),
    )
    .unwrap();
    let token = snapshot.servers[&s.url].token.clone();
    let lo = run(sparkles(s.home.path()).args(["auth", "logout"]));
    assert!(lo.status.success(), "{}", stderr(&lo));
    assert!(!std::fs::read_to_string(&creds).unwrap().contains("spk_"));
    if let Ok(data) = std::fs::read_to_string(creds.with_file_name("login-secrets.json")) {
        assert!(!data.contains(&token));
    }
    let r = reqwest::blocking::Client::new()
        .get(format!("{}/api/v1/auth/me", s.url))
        .bearer_auth(&token)
        .send()
        .unwrap();
    assert_eq!(r.status().as_u16(), 401);
}

/// `auth logout` and `auth status` act on the saved login, whatever `SPARKLES_TOKEN`
/// holds: the environment's token stays valid, and the forgotten one is revoked.
#[test]
fn logout_revokes_the_saved_token_and_not_the_environments() {
    let s = start();
    let (cookie, csrf) = alice_session(&s.url);
    let http = reqwest::blocking::Client::new();
    let mint = |name: &str| {
        let r = http
            .post(format!("{}/api/v1/auth/tokens", s.url))
            .header("cookie", &cookie)
            .header("x-sparkles-csrf", &csrf)
            .header("content-type", "application/json")
            .body(format!(r#"{{"name":"{name}"}}"#))
            .send()
            .unwrap();
        assert!(r.status().is_success(), "{}", r.status());
        let j: serde_json::Value = serde_json::from_slice(&r.bytes().unwrap()).unwrap();
        (
            j["id"].as_str().unwrap().to_string(),
            j["token"].as_str().unwrap().to_string(),
        )
    };
    let ((saved_id, saved), (env_id, env)) = (mint("saved"), mint("env"));
    let config = s.home.path().join("instances.json");
    std::fs::write(&config,serde_json::json!({"version":1,"instances":{"qa":{"kind":"remote","url":s.url,"environment":"staging"}}}).to_string()).unwrap();
    let l = run(sparkles(s.home.path())
        .env("SPARKLES_CONFIG", &config)
        .args(["auth", "login", "--server", "@qa", "--token", &saved]));
    assert!(l.status.success(), "{}", stderr(&l));
    assert!(!stdout(&l).contains(&saved));
    let migration = run(sparkles(s.home.path())
        .env("SPARKLES_CONFIG", &config)
        .env("SPARKLES_TOKEN", &env)
        .args(["auth", "migrate", "--server", "@qa"]));
    assert!(migration.status.success(), "{}", stderr(&migration));
    let st = run(sparkles(s.home.path())
        .env("SPARKLES_TOKEN", &env)
        .args(["auth", "status"]));
    assert!(
        stdout(&st).contains(&saved_id) && !stdout(&st).contains(&env_id),
        "{}",
        stdout(&st)
    );
    let lo = run(sparkles(s.home.path())
        .env("SPARKLES_TOKEN", &env)
        .args(["auth", "logout"]));
    assert!(lo.status.success(), "{}", stderr(&lo));
    let status = |token: &str| {
        http.get(format!("{}/api/v1/auth/me", s.url))
            .bearer_auth(token)
            .send()
            .unwrap()
            .status()
            .as_u16()
    };
    assert_eq!((status(&saved), status(&env)), (401, 200));
    // Saved-login status ignores ambient tokens even after logout.
    let st = run(sparkles(s.home.path())
        .env("SPARKLES_TOKEN", &env)
        .args(["auth", "status", "--server", &s.url]));
    assert!(stdout(&st).contains("not logged in"), "{}", stdout(&st));
}

#[test]
fn browser_login() {
    let s = start();
    let url_file = s.home.path().join("browser-url");
    let script = s.home.path().join("browser.sh");
    std::fs::write(
        &script,
        format!("#!/bin/sh\nprintf '%s' \"$1\" > '{}'\n", url_file.display()),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let child = sparkles(s.home.path())
        .env("BROWSER", &script)
        .args(["auth", "login", "--web", "--server", &s.url])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let t0 = Instant::now();
    let opened = loop {
        if let Ok(u) = std::fs::read_to_string(&url_file)
            && !u.is_empty()
        {
            break u;
        }
        assert!(
            t0.elapsed() < Duration::from_secs(30),
            "no browser was opened"
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(
        opened.starts_with(&format!("{}/ui/cli/authorize?", s.url)),
        "{opened}"
    );
    let q: std::collections::HashMap<String, String> =
        form_urlencoded::parse(opened.split_once('?').unwrap().1.as_bytes())
            .into_owned()
            .collect();
    // what the approval page does
    let (cookie, csrf) = alice_session(&s.url);
    let body = serde_json::json!({
        "port": q["port"].parse::<u32>().unwrap(),
        "state": q["state"],
        "codeChallenge": q["code_challenge"],
        "label": q["label"],
        "hostname": q["hostname"],
        "name": "laptop",
    });
    let r = reqwest::blocking::Client::new()
        .post(format!("{}/api/v1/auth/cli/authorize", s.url))
        .header("cookie", cookie)
        .header("x-sparkles-csrf", csrf)
        .header("content-type", "application/json")
        .body(body.to_string())
        .send()
        .unwrap();
    assert_eq!(r.status().as_u16(), 200);
    let redirect: serde_json::Value = serde_json::from_slice(&r.bytes().unwrap()).unwrap();
    let page = reqwest::blocking::get(redirect["redirect"].as_str().unwrap())
        .unwrap()
        .text()
        .unwrap();
    assert!(page.contains("authorized"), "{page}");
    let o = child.wait_with_output().unwrap();
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(stdout(&o).contains("as user:alice"), "{}", stdout(&o));
    assert!(
        std::fs::read_to_string(credentials(s.home.path()))
            .unwrap()
            .contains("tok_")
    );

    // over SSH without --web the device flow is chosen
    let mut child = sparkles(s.home.path())
        .env("SSH_CONNECTION", "1.2.3.4 5 6.7.8.9 22")
        .env("DISPLAY", ":0")
        .args(["auth", "login", "--server", &s.url])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut first = String::new();
    let mut err = BufReader::new(child.stderr.take().unwrap());
    while first.trim().is_empty() {
        first.clear();
        err.read_line(&mut first).unwrap();
    }
    assert!(first.contains("To authorize this device"), "{first}");
    let _ = child.kill();
    let _ = child.wait();
}

/// `sparkles mcp --url`: a stdio bridge to the `/mcp` of a running server, signed in
/// with the saved login or `--token`.
#[cfg(feature = "mcp")]
#[test]
fn mcp_bridge() {
    use std::sync::mpsc;
    let home = tempfile::tempdir().unwrap();
    // an API token that reads wiki
    let o = run(sparkles(home.path()).args([
        "auth",
        "token",
        "create",
        "--offline",
        "--name",
        "agent",
    ]));
    assert!(o.status.success());
    let token = stdout(&o).trim().to_string();
    let hash = regex::Regex::new(r#"hash = "([^"]+)""#)
        .unwrap()
        .captures(&stderr(&o))
        .unwrap()[1]
        .to_string();
    let cfg = home.path().join("auth.toml");
    std::fs::write(
        &cfg,
        format!(
            "version = 1\n[[tokens]]\nname = \"agent\"\nhash = \"{hash}\"\ndatasets = {{ wiki = \"read\" }}\n"
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let (_child, port) = common::ServerProcess::start(
        common::serve()
            .args(["--mem", "wiki", "--mem", "secret", "--mcp"])
            .arg("--data-dir")
            .arg(home.path().join("data"))
            .arg("--auth-config")
            .arg(&cfg),
        &home.path().join("server.log"),
    );
    let url = format!("http://127.0.0.1:{port}");
    let t0 = Instant::now();
    while reqwest::blocking::get(format!("{url}/api/v1/server/ready"))
        .map_or(true, |r| !r.status().is_success())
    {
        assert!(
            t0.elapsed() < Duration::from_secs(30),
            "server did not start"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let meta = serde_json::json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": {}
    });
    // run the bridge with `args`, send `messages`, and collect the answers to the requests
    let bridge = |args: &[&str], messages: Vec<serde_json::Value>| -> Vec<serde_json::Value> {
        let mut child = sparkles(home.path())
            .args(["ai", "mcp", "--url", &url])
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, rx) = mpsc::channel::<String>();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let mut answers = Vec::new();
        for m in messages {
            writeln!(stdin, "{m}").unwrap();
            stdin.flush().unwrap();
            if m.get("id").is_some() {
                let line = rx.recv_timeout(Duration::from_secs(30)).expect("no answer");
                answers.push(serde_json::from_str(&line).expect("stdout carries JSON-RPC"));
            }
        }
        drop(stdin);
        let status = child.wait().unwrap();
        assert!(status.success());
        answers
    };
    let list = |id: u64| {
        serde_json::json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": {"_meta": meta, "name": "list_datasets", "arguments": {}}})
    };
    // not signed in: the answer says how to sign in
    let a = bridge(&[], vec![list(1)]);
    let msg = a[0]["error"]["message"].as_str().unwrap_or_default();
    assert!(msg.contains("sparkles auth login"), "{}", a[0]);
    // with the token on the command line
    let a = bridge(&["--token", &token], vec![list(2)]);
    assert_eq!(a[0]["id"], 2);
    assert_eq!(
        a[0]["result"]["structuredContent"]["datasets"][0]["name"], "wiki",
        "{}",
        a[0]
    );
    assert_eq!(
        a[0]["result"]["structuredContent"]["datasets"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    // with the saved login, and the legacy handshake with its session
    let o = run(sparkles(home.path()).args(["auth", "login", "--server", &url, "--token", &token]));
    assert!(o.status.success(), "{}", stderr(&o));
    let a = bridge(
        &[],
        vec![
            serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
                "protocolVersion": "2025-11-25", "capabilities": {},
                "clientInfo": {"name": "e2e", "version": "1"}}}),
            serde_json::json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
            serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
            serde_json::json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": {"name": "sparql_query", "arguments": {"query": "ASK {}"}}}),
        ],
    );
    assert_eq!(a[0]["result"]["protocolVersion"], "2025-11-25", "{}", a[0]);
    let names: Vec<&str> = a[1]["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"sparql_query"), "{names:?}");
    let text = a[2]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.ends_with("true"), "{text}");
}

/// A client certificate signs in without a token, and it is what lets the health check
/// through `--tls-client-auth required`.
#[cfg(feature = "tls")]
#[test]
fn a_client_certificate_without_a_token() {
    let data = |name: &str| {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../sparkles-tls/testdata")
            .join(name)
    };
    let home = tempfile::tempdir().unwrap();
    let cfg = home.path().join("auth.toml");
    std::fs::write(
        &cfg,
        "version = 1\n[tls]\nprincipal = [\"cn\"]\n[external]\nallowed_users = [\"jane\"]\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let (_child, port) = common::ServerProcess::start(
        common::serve()
            .args(["--mem", "wiki", "--tls-client-auth", "required"])
            .arg("--data-dir")
            .arg(home.path().join("data"))
            .arg("--auth-config")
            .arg(&cfg)
            .arg("--tls-cert")
            .arg(data("server.pem"))
            .arg("--tls-key")
            .arg(data("server-key.pem"))
            .arg("--tls-client-ca")
            .arg(data("ca.pem")),
        &home.path().join("server.log"),
    );
    let client = |args: &[&str]| {
        let mut c = sparkles(home.path());
        c.args(args).env_remove("SPARKLES_TLS_IDENTITY");
        c
    };

    // the server's CA is not trusted here: a probe accepts any loopback certificate
    let addr = format!("127.0.0.1:{port}");
    let t0 = Instant::now();
    loop {
        let o = run(
            client(&["server", "ready", "--server", &addr, "--tls-identity"])
                .arg(data("software.pem")),
        );
        if o.status.success() {
            assert!(stdout(&o).contains("https://"), "{}", stdout(&o));
            break;
        }
        assert!(
            t0.elapsed() < Duration::from_secs(30),
            "server did not answer: {}",
            stderr(&o)
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        !run(&mut client(&["server", "ready", "--server", &addr]))
            .status
            .success()
    );

    let url = format!("https://{addr}");
    let mut status = client(&["auth", "status", "--server", &url]);
    status.env("SSL_CERT_FILE", data("ca.pem"));
    let o = run(&mut status);
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(stdout(&o).contains("not logged in"), "{}", stdout(&o));
    // the trust stores of Windows and macOS do not read SSL_CERT_FILE
    #[cfg(not(any(windows, target_vendor = "apple")))]
    {
        let o = run(status.arg("--tls-identity").arg(data("software.pem")));
        assert!(o.status.success(), "{}", stderr(&o));
        assert!(
            stdout(&o).contains("principal  cert:jane"),
            "{}",
            stdout(&o)
        );
    }
}

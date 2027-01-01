//! Servers and tokens from the environment and from the saved logins.
//!
//! The environment belongs to the whole process, so each case runs in a child of this
//! test binary with its own variables. The saved login is a file that the test writes,
//! which keeps the keychain of the machine out of it.

use axum::Router;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::get;
use sparkles_client::Client;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};

const PROBE: &str = "SPARKLES_CLIENT_TEST_PROBE";

/// The child's side: connect as the case says and make one request.
#[tokio::test]
async fn credentials_probe() {
    let Ok(probe) = std::env::var(PROBE) else {
        return;
    };
    let client = match probe.strip_prefix("url=") {
        Some(url) => Client::builder(url).saved_credentials().build(),
        None => Client::from_env(),
    };
    let result = match client {
        Ok(client) => client.ping().await,
        Err(e) => Err(e),
    };
    if let Err(e) = result {
        println!("probe failed: {e}");
    } else {
        println!("probe succeeded");
    }
}

struct Server {
    base: String,
    seen: Arc<Mutex<Vec<Option<String>>>>,
}

impl Server {
    async fn start() -> Self {
        let seen: Arc<Mutex<Vec<Option<String>>>> = Arc::default();
        let log = seen.clone();
        let handler = move |headers: HeaderMap| async move {
            let token = headers
                .get("authorization")
                .map(|v| v.to_str().unwrap().to_owned());
            log.lock().unwrap().push(token);
            (StatusCode::OK, "pong")
        };
        let app = Router::new().fallback(get(handler));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { base, seen }
    }

    /// Run the probe with these variables and no other Sparkles settings. Answers its
    /// report and the `Authorization` field of each request.
    async fn probe(&self, config: &Path, vars: &[(&str, &str)]) -> (String, Vec<Option<String>>) {
        let mut child = Command::new(std::env::current_exe().unwrap());
        child.args(["--exact", "credentials::credentials_probe", "--nocapture"]);
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().starts_with("SPARKLES_") {
                child.env_remove(name);
            }
        }
        child.env("XDG_CONFIG_HOME", config);
        child.env(PROBE, "env");
        child.envs(vars.iter().copied());
        let output = tokio::task::spawn_blocking(move || child.output().unwrap())
            .await
            .unwrap();
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        assert!(output.status.success(), "{text}");
        let report = text.lines().find_map(|l| l.find("probe ").map(|i| &l[i..]));
        let report = report.unwrap_or_else(|| panic!("no report: {text}"));
        (
            report.to_owned(),
            std::mem::take(&mut self.seen.lock().unwrap()),
        )
    }
}

/// A configuration directory that holds a login for `base`.
fn login(base: &str, token: &str, mode: u32) -> tempfile::TempDir {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
    let config = tempfile::tempdir().unwrap();
    let dir = config.path().join("sparkles");
    std::fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    let path = dir.join("credentials.toml");
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .unwrap();
    use std::io::Write;
    write!(
        file,
        "default_server = \"{base}\"\n[servers.\"{base}\"]\ntoken = \"{token}\"\n"
    )
    .unwrap();
    std::fs::set_permissions(&path, PermissionsExt::from_mode(mode)).unwrap();
    config
}

fn bearer(token: &str) -> Vec<Option<String>> {
    vec![Some(format!("Bearer {token}"))]
}

const OK: &str = "probe succeeded";

#[tokio::test]
async fn the_environment_names_the_server_and_the_token() {
    let server = Server::start().await;
    let base = server.base.as_str();
    let empty = tempfile::tempdir().unwrap();

    let vars = [("SPARKLES_SERVER", base), ("SPARKLES_TOKEN", "from-env")];
    let seen = server.probe(empty.path(), &vars).await;
    assert_eq!(seen, (OK.to_owned(), bearer("from-env")));

    // without a token the client is anonymous
    let seen = server.probe(empty.path(), &vars[..1]).await;
    assert_eq!(seen, (OK.to_owned(), vec![None]));

    // without a server there is nothing to connect to
    let (report, seen) = server.probe(empty.path(), &[]).await;
    assert!(report.contains("no server"), "{report}");
    assert!(seen.is_empty());
}

#[tokio::test]
async fn a_saved_login_supplies_what_the_environment_leaves_out() {
    let server = Server::start().await;
    let base = server.base.as_str();
    let config = login(base, "saved", 0o600);

    // the default server and its token
    let seen = server.probe(config.path(), &[]).await;
    assert_eq!(seen, (OK.to_owned(), bearer("saved")));

    // the same login for a URL that the program names
    let probe = format!("url={base}/");
    let seen = server.probe(config.path(), &[(PROBE, &probe)]).await;
    assert_eq!(seen, (OK.to_owned(), bearer("saved")));

    // the environment's token comes first, and an empty one counts as absent
    for (token, sent) in [("from-env", "from-env"), ("", "saved")] {
        let vars = [("SPARKLES_TOKEN", token)];
        let seen = server.probe(config.path(), &vars).await;
        assert_eq!(seen, (OK.to_owned(), bearer(sent)), "{token:?}");
    }

    // a login is not sent to another server
    let other = Server::start().await;
    let vars = [("SPARKLES_SERVER", other.base.as_str())];
    let seen = other.probe(config.path(), &vars).await;
    assert_eq!(seen, (OK.to_owned(), vec![None]));
}

#[tokio::test]
async fn a_login_that_others_can_read_is_refused() {
    let server = Server::start().await;
    let config = login(&server.base, "exposed", 0o644);
    let (report, seen) = server.probe(config.path(), &[]).await;
    assert!(report.starts_with("probe failed"), "{report}");
    assert!(!report.contains("exposed"), "{report}");
    assert!(seen.is_empty());
}

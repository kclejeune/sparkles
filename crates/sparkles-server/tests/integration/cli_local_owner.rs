//! Exercise lock contention and the actual CLI in an isolated user config.
use anyhow::Result;
use serde_json::{Value, json};
use sparkles_runtime::{
    config::{
        layout::Layout,
        session::{Advertisement, Connection, select},
    },
    remote::credentials::{self, ServerCreds},
    state::{AppState, DbType},
};
use std::{
    fs, os::unix::fs::PermissionsExt, path::Path, process::Command, sync::Arc, time::Duration,
};

fn cli(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_sparkles"))
        .env("SPARKLES_TOKEN", "ambient-sentinel")
        .envs(
            args.contains(&"@desktop/desk")
                .then_some([
                    ("SPARKLES_TLS_IDENTITY", "absent.pem"),
                    ("SPARKLES_TLS_PKCS11_MODULE", "absent.so"),
                ])
                .into_iter()
                .flatten(),
        )
        .env_remove("SPARKLES_SERVER")
        .args(args)
        .output()
        .unwrap()
}

const ASK: &[&str] = &[
    "query",
    "--server",
    "@desktop/desk",
    "--format",
    "json",
    "ASK {}",
];
const LOCAL: &[&str] = &[
    "query",
    "--data-dir",
    "catalog",
    "--dataset",
    "main",
    "ASK {}",
];

fn isolated(test: &str) -> Result<bool> {
    if std::env::var_os("SPARKLES_OWNER_TEST").is_some() {
        return Ok(false);
    }
    let home = tempfile::tempdir()?;
    let output = Command::new(std::env::current_exe()?)
        .current_dir(home.path())
        .env("SPARKLES_OWNER_TEST", "1")
        .env("HOME", home.path())
        .env("XDG_CONFIG_HOME", home.path().join("cfg"))
        .env("SPARKLES_CONFIG", home.path().join("instances.json"))
        .env(
            "DBUS_SESSION_BUS_ADDRESS",
            "unix:path=/nonexistent/sparkles",
        )
        .args([
            "--exact",
            &format!("cli_local_owner::{test}"),
            "--nocapture",
        ])
        .output()?;
    assert!(
        output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
        "{output:?}"
    );
    Ok(true)
}

fn catalog() -> Result<Arc<AppState>> {
    fs::write(
        "instances.json",
        r#"{"version":1,"instances":{"desk":{"kind":"embedded","environment":"local","dataDir":"catalog","dataset":"main"}}}"#,
    )?;
    let state = Arc::new(AppState::new(
        Path::new("catalog"),
        Default::default(),
        Duration::from_secs(20),
    )?);
    if state.datasets().is_empty() {
        state.create("main", DbType::Persistent)?;
    }
    Ok(state)
}

fn advertise(rt: &tokio::runtime::Runtime, state: &Arc<AppState>) -> Result<Advertisement> {
    let _guard = rt.enter();
    Advertisement::desktop(
        &state.data_dir,
        "desk",
        Layout::Native,
        sparkles_http::router(state.clone()),
    )
}

#[test]
fn desktop_capability_only_and_revocation() -> Result<()> {
    if isolated("desktop_capability_only_and_revocation")? {
        return Ok(());
    }
    let state = catalog()?;
    let rt = tokio::runtime::Runtime::new()?;
    let busy = cli(LOCAL);
    assert!(!busy.status.success() && !crate::common::stderr(&busy).contains("@desktop"));
    assert!(!cli(ASK).status.success());
    let guard = advertise(&rt, &state)?;
    let dir = Layout::Native.config()?;
    let file = dir.join("desktop-session.json");
    assert_eq!(dir.metadata()?.permissions().mode() & 0o777, 0o700);
    assert_eq!(file.metadata()?.permissions().mode() & 0o777, 0o600);
    let doc: Value = serde_json::from_slice(&fs::read(&file)?)?;
    let session = &doc["sessions"]["desk"];
    let origin = session["origin"].as_str().unwrap();
    credentials::save(
        origin,
        &ServerCreds {
            token: "saved-sentinel".into(),
            ..Default::default()
        },
        true,
    )?;
    assert_eq!(credentials::saved(origin)?.unwrap().token, "saved-sentinel");
    // The data listener accepts exactly one Authorization value and checks
    // it against tokens minted on this generation's authenticated channel.
    let result = cli(ASK);
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        serde_json::from_slice::<Value>(&result.stdout)?["boolean"],
        true
    );
    assert!(
        cli(&[
            "update",
            "--server",
            "@desktop/desk",
            "INSERT DATA {<urn:s> <urn:p> 1}"
        ])
        .status
        .success()
    );
    fs::write("input.nt", "<urn:s> <urn:p> <urn:o> .\n")?;
    let loaded = cli(&[
        "load",
        "--server",
        "@desktop/desk",
        "--dataset",
        "main",
        "input.nt",
    ]);
    assert!(loaded.status.success(), "{loaded:?}");
    for (group, action) in [("dataset", "stats"), ("graph", "schema")] {
        let result = cli(&[
            group,
            action,
            "--server",
            "@desktop/desk",
            "--dataset",
            "main",
        ]);
        assert!(result.status.success(), "{result:?}");
    }
    let busy = cli(LOCAL);
    assert!(
        !busy.status.success() && crate::common::stderr(&busy).contains("--server @desktop/desk"),
        "{busy:?}"
    );
    assert!(sparkles::catalog::lock_data_dir(&state.data_dir).is_err());
    let selection = select(Layout::Native, "desk", &state.data_dir)?;
    let access = Connection::open(&selection)?;
    let client = access.blocking()?;
    assert!(!fs::read_to_string(&file)?.contains(&access.token));
    for other in ["ambient-sentinel", "saved-sentinel"] {
        let query = || client.post(format!("{origin}/api/v1/datasets/main/sparql"));
        assert_eq!(query().bearer_auth(other).send()?.status(), 401);
        assert_eq!(
            query()
                .bearer_auth(&access.token)
                .header("authorization", format!("Bearer {other}"))
                .send()?
                .status(),
            401
        );
    }
    for path in [
        "/_desktop/v1/save",
        "/_desktop/v1/exposure",
        "/_desktop/v1/reset/preview",
        "/_desktop/v1/reset/commit",
        "/_desktop/v1/wipe",
        "/api/v1/server/settings",
        "/api/v1/datasets/main/settings",
        "/$/datasets",
    ] {
        assert_eq!(
            client
                .post(format!("{origin}{path}"))
                .bearer_auth(&access.token)
                .send()?
                .status(),
            403,
            "{path}"
        );
    }
    // Simulate a failed proof on a different socket of the very same PID.
    // A refusal must send neither a bearer nor an anonymous HTTP retry.
    let key = session["channel"].as_str().unwrap();
    use std::os::unix::fs::MetadataExt;
    let uid = file.metadata()?.uid();
    let record = format!("/tmp/sparkles-{uid}/{key}.json");
    let original = fs::read(&record)?;
    let mut metadata: Value = serde_json::from_slice(&original)?;
    let trap = std::net::TcpListener::bind("127.0.0.1:0")?;
    // Use a separate data listener. Even an anonymous fallback or a new
    // connection that fails before reaching the router must fail this test.
    let data = std::net::TcpListener::bind("127.0.0.1:0")?;
    let data_origin = format!("http://{}", data.local_addr()?);
    credentials::save(
        &data_origin,
        &ServerCreds {
            token: "saved-sentinel".into(),
            ..Default::default()
        },
        true,
    )?;
    assert_eq!(
        credentials::saved(&data_origin)?.unwrap().token,
        "saved-sentinel"
    );
    let mut changed = doc.clone();
    changed["sessions"]["desk"]["origin"] = json!(data_origin);
    metadata["session"]["origin"] = json!(data_origin);
    metadata["ipc"] = json!(trap.local_addr()?.port());
    fs::write(&record, serde_json::to_vec(&metadata)?)?;
    fs::write(&file, serde_json::to_vec(&changed)?)?;
    trap.set_nonblocking(true)?;
    data.set_nonblocking(true)?;
    let failure = rt.block_on(async {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::from_std(trap)?;
        let http = tokio::net::TcpListener::from_std(data)?;
        let child = tokio::task::spawn_blocking(|| {
            Command::new(env!("CARGO_BIN_EXE_sparkles"))
                .env("SPARKLES_TOKEN", "ambient-sentinel")
                .env_remove("SPARKLES_SERVER")
                .args(ASK)
                .output()
        });
        let (mut socket, _) =
            tokio::time::timeout(Duration::from_secs(10), listener.accept()).await??;
        let mut id = [0; 16];
        socket.read_exact(&mut id).await?;
        socket.write_all(&[0; 32]).await?;
        let mut rest = Vec::new();
        socket.read_to_end(&mut rest).await?;
        assert!(rest.is_empty());
        tokio::select! {
            biased;
            _ = http.accept() => anyhow::bail!("unexpected HTTP fallback at data origin"),
            result = child => {
                // Check the kernel backlog as well, in case the child exited
                // before the reactor delivered a readiness notification.
                assert!(http.into_std()?.accept().is_err_and(|e| e.kind() == std::io::ErrorKind::WouldBlock));
                Ok::<_, anyhow::Error>(result??)
            },
        }
    })?;
    fs::write(&file, serde_json::to_vec(&doc)?)?;
    assert!(
        !failure.status.success()
            && crate::common::stderr(&failure).contains("Desktop capability refused"),
        "{failure:?}"
    );
    fs::write(&record, &original)?;
    drop(guard);
    assert!(Connection::open(&selection).is_err());
    assert!(!cli(ASK).status.success());
    assert!(
        client
            .post(format!("{origin}/api/v1/datasets/main/sparql"))
            .bearer_auth(&access.token)
            .send()
            .is_err()
    );
    let _new = advertise(&rt, &state)?;
    assert!(Connection::open(&selection).is_err());
    assert!(cli(ASK).status.success());
    assert!(sparkles::catalog::lock_data_dir(&state.data_dir).is_err());
    Ok(())
}

#[test]
fn crash_and_reopen() -> Result<()> {
    if isolated("crash_and_reopen")? {
        return Ok(());
    }
    if std::env::var_os("SPARKLES_CRASH_OWNER").is_some() {
        let state = catalog()?;
        let rt = tokio::runtime::Runtime::new()?;
        let _owner = advertise(&rt, &state)?;
        assert!(cli(ASK).status.success());
        assert!(!cli(LOCAL).status.success());
        std::process::exit(42);
    }
    let crashed = Command::new(std::env::current_exe()?)
        .env("SPARKLES_CRASH_OWNER", "1")
        .args(["--exact", "cli_local_owner::crash_and_reopen"])
        .status()?;
    assert_eq!(crashed.code(), Some(42));
    let file = Layout::Native.config()?.join("desktop-session.json");
    assert!(fs::read_to_string(&file)?.contains("desk"));
    assert!(!cli(ASK).status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&file)?)?["sessions"],
        json!({})
    );
    let state = catalog()?;
    let rt = tokio::runtime::Runtime::new()?;
    let _new = advertise(&rt, &state)?;
    assert!(cli(ASK).status.success());
    assert!(!cli(LOCAL).status.success());
    Ok(())
}

#[test]
fn indeterminate_workspace_survives_overlay_reads() -> Result<()> {
    if isolated("indeterminate_workspace_survives_overlay_reads")? {
        return Ok(());
    }
    let state = catalog()?;
    let rt = tokio::runtime::Runtime::new()?;
    let _first = advertise(&rt, &state)?;
    let other = tempfile::tempdir()?;
    let _lock = sparkles::catalog::lock_data_dir(other.path())?;
    let _second = {
        let _enter = rt.enter();
        Advertisement::desktop(other.path(), "other", Layout::Native, axum::Router::new())?
    };
    let file = Layout::Native.config()?.join("desktop-session.json");
    let before = fs::read(&file)?;
    let doc: Value = serde_json::from_slice(&before)?;
    let entry = &doc["sessions"]["desk"];
    let selection = select(Layout::Native, "desk", &state.data_dir)?;
    // Make a held generation temporarily unreadable to the private file
    // provider. Both the requested and unrelated workspace must survive.
    use std::os::unix::fs::MetadataExt;
    let lease = format!(
        "/tmp/sparkles-{}/{}",
        file.metadata()?.uid(),
        entry["generation"].as_str().unwrap()
    );
    fs::set_permissions(&lease, fs::Permissions::from_mode(0o644))?;
    assert!(select(Layout::Native, "desk", &state.data_dir).is_err());
    assert!(Connection::open(&selection).is_err());
    let second = select(Layout::Native, "other", other.path())?;
    Connection::open(&second)?;
    assert_eq!(fs::read(&file)?, before);
    fs::set_permissions(&lease, fs::Permissions::from_mode(0o600))?;
    Connection::open(&selection)?;
    assert_eq!(fs::read(&file)?, before);
    Ok(())
}

#[test]
fn expiry_stops_live_query_and_allows_new_consent() -> Result<()> {
    if isolated("expiry_stops_live_query_and_allows_new_consent")? {
        return Ok(());
    }
    let state = catalog()?;
    let rt = tokio::runtime::Runtime::new()?;
    // Leave a second response unread until the server drops its body.
    // The channel closes only after both the router and the writer go away.
    let (writing, mut stopped) = tokio::sync::mpsc::channel::<()>(1);
    let flood = axum::routing::get(move || async move {
        axum::body::Body::from_stream(futures_util::stream::unfold(
            writing,
            |writing| async move {
                let chunk = axum::body::Bytes::from_static(&[0; 65536]);
                Some((Ok::<_, std::io::Error>(chunk), writing))
            },
        ))
    });
    let backend = axum::Router::new()
        .route("/api/v1/datasets/main/stats", flood)
        .fallback_service(sparkles_http::router(state.clone()));
    let guard = {
        let _enter = rt.enter();
        Advertisement::desktop_for(
            &state.data_dir,
            "desk",
            Layout::Native,
            backend,
            Duration::from_secs(3),
        )?
    };
    let selection = select(Layout::Native, "desk", &state.data_dir)?;
    let access = Connection::open(&selection)?;
    let http = access.http().build()?;
    let live = format!("{}/api/v1/datasets/main/live?query=ASK+%7B%7D", access.base);
    rt.block_on(async {
        let mut response = http
            .get(&live)
            .bearer_auth(&access.token)
            .send()
            .await?
            .error_for_status()?;
        let first = response.chunk().await?.unwrap();
        assert!(String::from_utf8_lossy(&first).contains("snapshot"));
        let stalled = http
            .get(format!("{}/api/v1/datasets/main/stats", access.base))
            .bearer_auth(&access.token)
            .send()
            .await?
            .error_for_status()?;
        assert!(!guard.expired());
        // No more commits. The server must end this idle SSE connection
        // without waiting for a fresh request or a reader timeout.
        let next = tokio::time::timeout(Duration::from_secs(4), response.chunk()).await?;
        assert!(!matches!(next, Ok(Some(_))));
        assert!(guard.expired());
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(1), stopped.recv()).await?,
            None
        );
        drop(stalled);
        assert!(
            http.get(&live)
                .bearer_auth(&access.token)
                .send()
                .await
                .is_err()
        );
        Ok::<_, anyhow::Error>(())
    })?;
    assert!(Connection::open(&selection).is_err());
    assert!(!cli(ASK).status.success());
    let _renewed = advertise(&rt, &state)?;
    drop(guard);
    assert!(Connection::open(&selection).is_err());
    let fresh = Connection::open(&select(Layout::Native, "desk", &state.data_dir)?)?;
    assert_eq!(
        fresh
            .blocking()?
            .get(format!("{}/api/v1/openapi.json", fresh.base))
            .bearer_auth(&access.token)
            .send()?
            .status(),
        401
    );
    assert!(cli(ASK).status.success());
    Ok(())
}

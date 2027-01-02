//! The server state and routes of a local workspace: what `sparkles serve` composes with its
//! default flags, without the network-facing parts.
use anyhow::Result;
use sparkles::{outbound::OutboundPolicy, vector::embed};
use sparkles_assist::ingest;
use sparkles_runtime::{
    assistant, backup, jobs,
    model_store::{Download, LocalModels, ServerProviders},
    notify, reasoning, settings,
    state::{self, AppState, AppStateBuilder},
    watches,
};
use std::{
    ffi::{OsStr, OsString},
    path::Path,
    sync::{Arc, Once, mpsc},
    thread,
    time::Duration,
};

/// Answer as the conversion child of a running Desktop, which `main` checks before anything
/// else starts. PDF and Office files convert in such a child on Linux, under its limits.
pub fn convert_child(mut args: impl Iterator<Item = OsString>) {
    if args.next().as_deref() == Some(OsStr::new(ingest::isolate::CHILD_ARG)) {
        std::process::exit(ingest::isolate::child_main(args.collect()));
    }
    ingest::isolate::enable();
}

/// Open the workspace at `path` with its model providers, backups and agent features. Opening
/// adds no file beside the catalog, which [Local recovery](crate::reset) depends on.
pub fn open(path: &Path, outbound: OutboundPolicy) -> Result<Arc<AppState>> {
    use_dictionaries(path);
    let builder = AppStateBuilder::new(path, Default::default(), Duration::from_secs(30));
    let mut st = sparkles_assist::configure_builder(builder).build()?;
    st.outbound = outbound;
    let models = Arc::new(LocalModels::new(
        path.join("models"),
        Download::Off,
        st.outbound.clone(),
    ));
    st.local_models = Some(models.clone());
    // One process serves every open workspace. Each catalog gets its own environment, and
    // that of the process stays without providers, so an index reaches only the providers
    // and keys of its own workspace.
    let providers = Arc::new(ServerProviders::new(models));
    st.catalog
        .set_embedding_environment(Some(embed::Environment {
            outbound: st.outbound.clone(),
            providers: Some(providers.clone()),
            ..Default::default()
        }));
    // The workspace still opens when its server-wide configuration is unusable, such as with a
    // secrets key that only a deployment has. Locking it keeps what could not be read.
    for loaded in [backups(&mut st), configuration(&mut st)] {
        if let Err(e) = loaded {
            eprintln!(
                "Sparkles opened {} with its configuration locked: {e:#}",
                path.display()
            );
            st.config_registry.lock_config = true;
        }
    }
    // Only the datasets that enable automatic runs get them.
    st.auto_reason = Some(reasoning::AutoReason::per_dataset());
    ingest::set_runtime(&mut st, ingest::Runtime::new(&Default::default()));
    let st = Arc::new(st);
    providers.attach(&st);
    Ok(st)
}

/// The backup repositories and policies that the workbench saves.
fn backups(st: &mut AppState) -> Result<()> {
    let tasks = state::default_backup_max_tasks();
    let b = backup::BackupState::new(&st.data_dir, None, tasks)?;
    st.catalog.share_repositories(b.registry.clone())?;
    st.backup = Some(Arc::new(b));
    Ok(())
}

/// The model providers and secrets that the workbench saves.
fn configuration(st: &mut AppState) -> Result<()> {
    st.settings.server.sealing = settings::secrets::Sealing::start(None, &st.data_dir)?;
    settings::server::start(st, None, &Default::default())?;
    settings::secrets::record_inventory(st)
}

/// Every route of `sparkles serve` except the workbench, which Desktop mounts itself.
pub fn router(st: &Arc<AppState>) -> axum::Router {
    sparkles_assist::router(st.clone())
}

/// The schedules of an open workspace. The tasks end with the runtime that they started on.
pub struct Schedules {
    follower: Option<(mpsc::Sender<()>, thread::JoinHandle<()>)>,
}

impl Schedules {
    /// Start the schedules of `st` on the current runtime.
    pub fn start(st: &Arc<AppState>) -> Result<Schedules> {
        let runtime = tokio::runtime::Handle::current();
        backup::start_managed(st, &runtime);
        sparkles_assist::graphrag::refresh::start(st, &runtime);
        assistant::spawn_pruning(st.clone());
        notify::events::spawn(st.clone());
        jobs::spawn(st);
        ingest::maintain::spawn_schedule(st.clone());
        sparkles_http::history::spawn_tick(st.clone(), Duration::from_secs(60));
        Ok(Schedules {
            follower: Some(follow_watches(st)?),
        })
    }

    /// End the schedule threads, and drop `st` after every other holder, so that its stores are
    /// closed when this returns. Call it once the state drains and the runtime is gone. A thread that dropped the state last would still be closing
    /// stores after the catalog has reported its release.
    pub fn close(mut self, mut st: Arc<AppState>) {
        if let Some((stop, follower)) = self.follower.take() {
            drop(stop);
            let _ = follower.join();
        }
        if let Some(backup) = &st.backup {
            backup.stop_scheduler();
        }
        while let Err(shared) = Arc::try_unwrap(st) {
            st = shared;
            thread::sleep(Duration::from_millis(5));
        }
    }
}

/// Follow the watched branches as `watches::spawn` does, on a thread that can be joined. That
/// one holds the state between its rounds, which would leave it the last holder.
fn follow_watches(st: &Arc<AppState>) -> Result<(mpsc::Sender<()>, thread::JoinHandle<()>)> {
    let weak = Arc::downgrade(st);
    let (stop, stopped) = mpsc::channel::<()>();
    let follower = thread::Builder::new()
        .name("sparkles-watches".into())
        .spawn(move || {
            let mut followers = watches::follow::Followers::default();
            while let Err(mpsc::RecvTimeoutError::Timeout) =
                stopped.recv_timeout(Duration::from_secs(1))
            {
                let Some(st) = weak.upgrade() else { return };
                followers.step(&st);
                watches::deliver::flush(&st);
            }
        })?;
    Ok((stop, follower))
}

/// Read the Japanese, Korean and Chinese dictionaries of the first workspace that has some. The
/// directory belongs to the process, so a later workspace cannot replace one in use.
fn use_dictionaries(path: &Path) {
    static FOUND: Once = Once::new();
    let dir = path.join("text-dicts");
    if std::env::var_os("SPARKLES_TEXT_DICTS").is_none() && dir.is_dir() {
        FOUND.call_once(|| sparkles::text::dict::set_dir(dir));
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::server::Server;
    use axum::{
        Json, Router,
        http::{HeaderMap, Method, StatusCode, Uri, header},
        routing::post,
    };
    use serde_json::{Value, json};
    use sparkles_runtime::config::launch;
    use std::{collections::BTreeSet, sync::Mutex, time::Instant};

    type Client = reqwest::blocking::Client;

    fn start(path: &Path) -> Result<Server> {
        Server::start(
            launch::Target::Catalog(path.into()),
            Router::new(),
            Router::new(),
        )
    }

    fn stop(mut server: Server) -> Result<()> {
        server.stop();
        server.join()
    }

    /// One request of the WebView, as the workbench makes it.
    fn call(
        server: &Server,
        method: Method,
        path: &str,
        body: Value,
    ) -> Result<(StatusCode, Value)> {
        let session = &server.session;
        let mut request = Client::builder()
            .no_proxy()
            .build()?
            .request(method, format!("{}{path}", session.origin))
            .bearer_auth(&session.token)
            .header(header::ORIGIN, &session.origin);
        if !body.is_null() {
            request = request
                .header(header::CONTENT_TYPE, "application/json")
                .body(body.to_string());
        }
        let response = request.send()?;
        let status = response.status();
        let text = response.text()?;
        Ok((
            status,
            serde_json::from_str(&text).unwrap_or(Value::String(text)),
        ))
    }

    fn ok(server: &Server, method: Method, path: &str, body: Value) -> Result<Value> {
        let (status, body) = call(server, method, path, body)?;
        anyhow::ensure!(status.is_success(), "{path}: {status} {body}");
        Ok(body)
    }

    fn entries(path: &Path) -> Result<BTreeSet<String>> {
        std::fs::read_dir(path)?
            .map(|e| Ok(e?.file_name().to_string_lossy().into_owned()))
            .collect()
    }

    /// Poll a task of the workbench until it ends.
    fn finish(server: &Server, task: &Value) -> Result<Value> {
        let id = task["id"].as_str().or(task["taskId"].as_str());
        let path = format!("/api/v1/server/tasks/{}", id.unwrap_or_default());
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let task = ok(server, Method::GET, &path, Value::Null)?;
            match task["state"].as_str() {
                Some("queued" | "running") if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                _ => return Ok(task),
            }
        }
    }

    /// Every page of the sidebar reads its data, and no page reports a missing feature.
    #[test]
    fn every_sidebar_page_finds_its_feature() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let server = start(dir.path())?;
        for (page, path) in [
            ("Dashboards", "/api/v1/dashboards"),
            ("Ask", "/api/v1/datasets/main/settings/assistant"),
            ("Explore", "/api/v1/datasets/main/stats"),
            ("Browse", "/api/v1/datasets/main/ontology"),
            ("GraphQL", "/api/v1/datasets/main/graphql/config"),
            ("Workbench", "/api/v1/datasets/main/settings/validation"),
            ("Mappings", "/api/v1/datasets/main/mappings"),
            ("Change requests", "/api/v1/datasets/main/change-requests"),
            ("Similar", "/api/v1/datasets/main/indexes/vector"),
            ("Memory", "/api/v1/datasets/main/memory/inbox"),
            ("Memory", "/api/v1/datasets/main/memory/maintenance"),
            ("Memory", "/api/v1/datasets/main/ai/graphrag"),
            ("Datasets", "/api/v1/datasets/main/reasoning"),
            ("Datasets", "/api/v1/datasets/main/indexes/text"),
            ("Datasets", "/api/v1/datasets/main/indexes/geo"),
            ("Datasets", "/api/v1/datasets/main/backups"),
            ("Datasets", "/api/v1/datasets/main/ai/ingestions"),
            ("Sources", "/api/v1/server/catalog/resources"),
            ("Server", "/api/v1/server"),
            ("Server", "/api/v1/server/settings/models"),
            ("Server", "/api/v1/server/models"),
            ("Server", "/api/v1/server/secrets"),
            ("Server", "/api/v1/server/notifications"),
            ("Backups", "/api/v1/server/backups/repositories"),
            ("Backups", "/api/v1/server/backups/policies"),
            ("Watches", "/api/v1/server/watches"),
        ] {
            let (status, body) = call(&server, Method::GET, path, Value::Null)?;
            // GraphQL starts without a schema, which its page offers to create
            let unset = body["error"] == "no GraphQL configuration for /main";
            assert!(
                status == StatusCode::OK || unset,
                "{page}: {path}: {status} {body}"
            );
            assert!(
                !body.to_string().contains("built without"),
                "{page}: {body}"
            );
        }
        let info = ok(&server, Method::GET, "/api/v1/server", Value::Null)?;
        assert_eq!(info["capabilities"]["config"]["lockConfig"], false);
        let documents = ok(
            &server,
            Method::GET,
            "/api/v1/datasets/main/ai/ingestions",
            Value::Null,
        )?;
        assert_eq!(
            documents["capabilities"],
            json!({"pdf": true, "ocr": false, "office": true})
        );
        stop(server)
    }

    /// Ask needs the `mcp` feature first and a model provider second. A new workspace lacks
    /// only the provider.
    #[test]
    fn ask_reports_mcp_as_built_in() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let server = start(dir.path())?;
        let st = server.state.upgrade().unwrap();
        let ds = st.datasets()["main"].clone();
        let settings = assistant::settings(&st, &ds);
        assert_eq!(
            assistant::ask_status(&st, &settings),
            Err("this server has no model providers (serve --model-config)")
        );
        drop((ds, st));
        let (status, body) = call(
            &server,
            Method::POST,
            "/api/v1/datasets/main/ai/asks",
            json!({"question": "Which teams are there?"}),
        )?;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let body = body.to_string();
        assert!(body.contains("no model providers"), "{body}");
        assert!(!body.contains("mcp feature"), "{body}");
        stop(server)
    }

    #[test]
    fn cypher_and_memory_work_on_a_new_workspace() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let server = start(dir.path())?;
        let query = json!({"query": "RETURN 1 AS one"});
        let rows = ok(&server, Method::POST, "/api/v1/datasets/main/cypher", query)?;
        assert!(rows.to_string().contains("one"), "{rows}");
        // recall reaches the memory pipeline, which asks for an index first
        let recall = json!({"query": "teams"});
        let path = "/api/v1/datasets/main/memory/recall";
        let (status, body) = call(&server, Method::POST, path, recall.clone())?;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["code"], "no-search-index", "{body}");
        let index = "/api/v1/datasets/main/indexes/text";
        let task = ok(&server, Method::PUT, index, json!({}))?;
        finish(&server, &task)?;
        ok(&server, Method::POST, path, recall)?;
        stop(server)
    }

    /// The `mapping-sqlite` reader, through a connection that the workbench saves.
    #[test]
    fn a_mapping_reads_a_sqlite_file() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let other = tempfile::tempdir()?;
        let file = other.path().join("shop.sqlite");
        sparkles::mapping::rusqlite::Connection::open(&file)?.execute_batch(
            "CREATE TABLE customer (id INTEGER PRIMARY KEY, name TEXT);
             INSERT INTO customer VALUES (1, 'Ann');",
        )?;
        let server = start(dir.path())?;
        ok(
            &server,
            Method::PATCH,
            "/api/v1/server/settings/connections",
            json!({"connections": {"shop": {"kind": "sqlite", "path": file}}}),
        )?;
        let session = &server.session;
        let client = Client::builder().no_proxy().build()?;
        client
            .put(format!(
                "{}/api/v1/datasets/main/mappings/shop",
                session.origin
            ))
            .bearer_auth(&session.token)
            .header(header::ORIGIN, &session.origin)
            .header(header::CONTENT_TYPE, "text/turtle")
            .body(
                r#"@prefix rr: <http://www.w3.org/ns/r2rml#> .
                <#c> rr:logicalTable [ rr:tableName "customer" ] ;
                  rr:subjectMap [ rr:template "http://example.org/c/{id}" ] ;
                  rr:predicateObjectMap [ rr:predicate <http://example.org/name> ;
                    rr:objectMap [ rr:column "name" ] ] ."#,
            )
            .send()?
            .error_for_status()?;
        let run = "/api/v1/datasets/main/mappings/shop/run";
        ok(&server, Method::POST, run, Value::Null)?;
        let ask = "/main/sparql?query=ASK%20%7B%20%3Fs%20%3Chttp%3A%2F%2Fexample.org%2Fname%3E\
                   %20%22Ann%22%20%7D";
        let found = ok(&server, Method::GET, ask, Value::Null)?;
        assert_eq!(found["boolean"], true, "{found}");
        stop(server)
    }

    #[test]
    fn a_dataset_backs_up_to_a_folder_and_the_repository_survives_a_restart() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let repository = tempfile::tempdir()?;
        let server = start(dir.path())?;
        ok(
            &server,
            Method::POST,
            "/api/v1/server/backups/repositories",
            json!({"name": "local", "type": "fs", "path": repository.path()}),
        )?;
        let task = ok(
            &server,
            Method::POST,
            "/api/v1/datasets/main/backups",
            json!({"repository": "local", "name": "first"}),
        )?;
        let task = finish(&server, &task)?;
        assert!(task["error"].is_null(), "{task}");
        stop(server)?;
        let server = start(dir.path())?;
        let backups = ok(
            &server,
            Method::GET,
            "/api/v1/datasets/main/backups",
            Value::Null,
        )?;
        assert!(backups.to_string().contains("first"), "{backups}");
        stop(server)
    }

    #[test]
    fn model_providers_and_secrets_survive_a_restart() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let server = start(dir.path())?;
        ok(
            &server,
            Method::PUT,
            "/api/v1/server/secrets/gateway",
            json!({"value": "sk-desktop"}),
        )?;
        ok(
            &server,
            Method::PUT,
            "/api/v1/server/settings/models",
            provider("https://models.example/v1"),
        )?;
        stop(server)?;
        let server = start(dir.path())?;
        let st = server.state.upgrade().unwrap();
        let (_, url, key) = (st.models().unwrap())
            .embedding_endpoint("gateway", "m")
            .unwrap();
        assert_eq!(url, "https://models.example/v1/embeddings");
        assert_eq!(key.as_deref(), Some("sk-desktop"));
        drop(st);
        stop(server)
    }

    fn provider(endpoint: &str) -> Value {
        let pair = json!([{"provider": "gateway", "model": "m"}]);
        json!({
            "providers": {"gateway": {
                "kind": "openai", "endpoint": endpoint, "apiKey": {"secret": "gateway"},
                "allowedModels": ["m"],
            }},
            "roles": {"draft": pair, "repair": pair, "summarize": pair},
        })
    }

    /// An ask runs through the model call and the drafted query. The stand-in provider listens
    /// on loopback, which the policy of a real workspace refuses.
    #[test]
    fn ask_answers_through_a_configured_provider() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let allowed = OutboundPolicy {
            allow_private: true,
            ..Default::default()
        };
        let runtime = tokio::runtime::Runtime::new()?;
        let st = open(dir.path(), allowed)?;
        st.create("main", sparkles_runtime::state::DbType::Persistent)?;
        runtime.block_on(async {
            let draft = json!({
                "query": "SELECT ?team WHERE { VALUES ?team { <urn:team:payments> } }",
                "explanation": "It lists the teams.", "assumptions": [],
                "clarify": {"question": "", "choices": []},
                "graph": {"subject": "", "predicate": "", "object": ""},
            });
            let reply = json!({
                "choices": [{"message": {"role": "assistant", "content": draft.to_string()},
                             "finish_reason": "stop"}],
                "usage": {"prompt_tokens": 10, "completion_tokens": 5},
            });
            let model = Router::new().route(
                "/v1/chat/completions",
                post(move || async move { Json(reply) }),
            );
            let listen = || tokio::net::TcpListener::bind("127.0.0.1:0");
            let (provides, serves) = (listen().await?, listen().await?);
            let endpoint = format!("http://{}/v1", provides.local_addr()?);
            let origin = format!("http://{}", serves.local_addr()?);
            tokio::spawn(axum::serve(provides, model).into_future());
            tokio::spawn(axum::serve(serves, router(&st)).into_future());
            let client = reqwest::Client::builder().no_proxy().build()?;
            let send = |method: Method, path: &str, body: Value| {
                let request = client
                    .request(method, format!("{origin}{path}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::ACCEPT, "application/json")
                    .body(body.to_string());
                async move {
                    let response = request.send().await?;
                    let status = response.status();
                    let text = response.text().await?;
                    anyhow::ensure!(status.is_success(), "{status}: {text}");
                    Ok(text)
                }
            };
            send(
                Method::PUT,
                "/api/v1/server/secrets/gateway",
                json!({"value": "sk-desktop"}),
            )
            .await?;
            send(
                Method::PUT,
                "/api/v1/server/settings/models",
                provider(&endpoint),
            )
            .await?;
            send(
                Method::PUT,
                "/api/v1/datasets/main/settings/assistant",
                json!({"enabled": true}),
            )
            .await?;
            let answer = send(
                Method::POST,
                "/api/v1/datasets/main/ai/asks",
                json!({"question": "Which teams are there?", "summary": false}),
            )
            .await?;
            assert!(answer.contains("urn:team:payments"), "{answer}");
            anyhow::Ok(())
        })
    }

    /// Local recovery refuses a workspace that holds anything but its own files.
    #[test]
    fn opening_a_workspace_adds_only_the_catalog() -> Result<()> {
        let dir = tempfile::tempdir()?;
        for _ in 0..2 {
            let server = start(dir.path())?;
            call(&server, Method::GET, "/api/v1/datasets", Value::Null)?;
            stop(server)?;
        }
        let allowed = ["catalog.lock", "config.json", "databases"].map(str::to_owned);
        let found = entries(dir.path())?;
        assert!(found.is_subset(&allowed.into()), "{found:?}");
        Ok(())
    }

    #[test]
    fn unreadable_configuration_locks_it_and_keeps_the_file() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let server = start(dir.path())?;
        ok(
            &server,
            Method::PUT,
            "/api/v1/server/settings/models",
            json!({"providers": {"open": {"kind": "openai", "endpoint": "https://models.example/v1"}}}),
        )?;
        stop(server)?;
        let layer = dir.path().join("models.json");
        assert!(layer.is_file());
        std::fs::write(&layer, "{")?;
        let server = start(dir.path())?;
        let info = ok(&server, Method::GET, "/api/v1/server", Value::Null)?;
        assert_eq!(info["capabilities"]["config"]["lockConfig"], true);
        ok(
            &server,
            Method::GET,
            "/main/sparql?query=ASK%20%7B%7D",
            Value::Null,
        )?;
        let (status, _) = call(
            &server,
            Method::PUT,
            "/api/v1/server/settings/models",
            json!({"providers": {}}),
        )?;
        assert!(status.is_client_error(), "{status}");
        stop(server)?;
        assert_eq!(std::fs::read_to_string(layer)?, "{");
        Ok(())
    }

    /// Every workspace runs in this process. An index that names a provider which only
    /// another workspace defines fails, and a name that both define stays with its own
    /// workspace's endpoint and key. This holds for each dataset and branch, whenever it
    /// was opened.
    #[test]
    fn a_workspace_never_uses_the_provider_of_another() -> Result<()> {
        let runtime = tokio::runtime::Runtime::new()?;
        let received: Arc<Mutex<Vec<String>>> = Arc::default();
        let record = received.clone();
        let model = move |uri: Uri, headers: HeaderMap, Json(body): Json<Value>| async move {
            let key = headers[header::AUTHORIZATION].to_str().unwrap();
            let input = body["input"].as_array().unwrap();
            let call = format!("{uri} {key} {}", body["input"]);
            record.lock().unwrap().push(call);
            let vector = |index| json!({"index": index, "embedding": [1.0, 0.0, 0.0]});
            Json(json!({"data": (0..input.len()).map(vector).collect::<Vec<_>>()}))
        };
        let model = Router::new().fallback(post(model));
        let listener = runtime.block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))?;
        let origin = format!("http://{}", listener.local_addr()?);
        runtime.spawn(axum::serve(listener, model).into_future());

        let allowed = OutboundPolicy {
            allow_private: true,
            ..Default::default()
        };
        let define = |st: &AppState, name: &str| -> Result<()> {
            let config = json!({"providers": {"gateway": {
                "kind": "openai", "endpoint": format!("{origin}/{name}"),
                "apiKey": {"secret": "key"},
            }}});
            let file = st.data_dir.join("key");
            std::fs::write(&file, format!("key-of-{name}"))?;
            st.set_models(Some(Arc::new(sparkles_runtime::models::Models::new(
                sparkles_runtime::models::ModelsConfig::parse(&config.to_string())?,
                [("key".into(), embed::SecretSource::File(file))].into(),
                allowed.clone(),
            ))));
            Ok(())
        };
        let embed = |ds: &sparkles::Dataset, text: &str| -> Result<embed::EmbeddingStatus> {
            ds.load_str(
                &format!("<urn:{text}> <urn:label> \"{text}\" ."),
                sparkles::io::RdfFormat::NTriples,
            )?;
            let vectors = ds.indexes().vector();
            let config = json!({"predicate": "urn:vector", "dimension": 3, "embedding": {
                "provider": "gateway", "model": "m", "predicates": ["urn:label"],
            }});
            vectors.put("v", serde_json::from_value(config)?)?;
            ds.store().retry_embedding();
            let _ = vectors.embed_until_idle(Duration::from_secs(5));
            Ok(vectors.embedding_status("v").unwrap())
        };
        let (one, two) = (tempfile::tempdir()?, tempfile::tempdir()?);
        let one = open(one.path(), allowed.clone())?;
        let first = one.create("first", state::DbType::Persistent)?;
        first.dataset.create_branch("early", &Default::default())?;
        let two = open(two.path(), allowed.clone())?;
        define(&two, "two")?;
        let other = two.create("other", state::DbType::Persistent)?;
        // created while the other workspace is open
        let later = one.create("later", state::DbType::Mem)?;
        let early = first.dataset.branch("early")?;
        for ds in [&first.dataset, &later.dataset, &early] {
            let status = embed(ds, "private")?;
            let error = status.last_error.expect("no provider").message;
            assert!(error.contains("no model configuration"), "{error}");
            assert_eq!(status.embedded, 0);
            let query = sparkles::store::embed_texts(
                &ds.store().snapshot(),
                "urn:vector",
                &["private"],
                true,
            );
            assert!(query.is_err());
        }
        assert!(received.lock().unwrap().is_empty(), "{received:?}");

        assert_eq!(embed(&other.dataset, "theirs")?.embedded, 1);
        define(&one, "one")?;
        assert!(embed(&first.dataset, "ours")?.embedded > 0);
        let received = received.lock().unwrap();
        let calls = |name: &str| {
            let start = format!("/{name}/embeddings Bearer key-of-{name} ");
            let calls = received.iter().filter_map(|c| c.strip_prefix(&start));
            calls.collect::<Vec<_>>().join(" ")
        };
        assert_eq!(calls("two"), r#"["theirs"]"#, "{received:?}");
        let ours = calls("one");
        assert!(ours.contains("ours") && ours.contains("private"), "{ours}");
        assert!(
            received
                .iter()
                .all(|c| !c.starts_with("/two") || c.contains("theirs"))
        );
        Ok(())
    }

    /// The scheduler sleeps for up to a minute between its evaluations, which must not
    /// leave a thread behind for each workspace that was open.
    #[test]
    fn closing_a_workspace_ends_its_backup_scheduler() -> Result<()> {
        let dir = tempfile::tempdir()?;
        for _ in 0..2 {
            let server = start(dir.path())?;
            let backup = server.state.upgrade().unwrap().backup.clone().unwrap();
            assert!(backup.scheduler_running());
            let stopped = Instant::now();
            stop(server)?;
            assert!(!backup.scheduler_running());
            assert!(stopped.elapsed() < crate::server::SHUTDOWN_WAIT);
        }
        Ok(())
    }

    /// Start an ingestion in `server` that waits for the confirmation of its estimate. It
    /// stops before any request to its model provider.
    pub(crate) fn pending_ingestion(server: &Server) -> Result<Arc<ingest::Task>> {
        pending_ingestion_at(server, "https://models.example/v1")
    }

    /// Start an ingestion in `server` whose model provider has received a request and does
    /// not answer it while the returned connection is open.
    pub(crate) fn stalled_ingestion(
        server: &Server,
    ) -> Result<(Arc<ingest::Task>, std::net::TcpStream)> {
        let provider = std::net::TcpListener::bind("127.0.0.1:0")?;
        let task = pending_ingestion_at(server, &format!("http://{}", provider.local_addr()?))?;
        let confirm = format!("/api/v1/datasets/main/ai/ingestions/{}/confirm", task.id);
        ok(server, Method::POST, &confirm, Value::Null)?;
        let (sent, connection) = mpsc::channel();
        thread::spawn(move || sent.send(provider.accept()));
        let (mut connection, _) = connection.recv_timeout(Duration::from_secs(30))??;
        // the request has started to arrive
        std::io::Read::read_exact(&mut connection, &mut [0; 4])?;
        Ok((task, connection))
    }

    fn pending_ingestion_at(server: &Server, endpoint: &str) -> Result<Arc<ingest::Task>> {
        let pair = json!([{"provider": "gateway", "model": "m"}]);
        for (method, path, body) in [
            (
                Method::PUT,
                "/api/v1/server/settings/models",
                json!({"providers": {"gateway": {
                    "kind": "openai", "endpoint": endpoint, "allowedModels": ["m"],
                }}, "roles": {"extract": pair}}),
            ),
            (
                Method::PUT,
                "/api/v1/datasets/main/settings/assistant",
                json!({"enabled": true, "ingest": true, "send": "documents"}),
            ),
            (
                Method::PATCH,
                "/api/v1/datasets/main/settings/ingest",
                json!({"confirmTokens": 1}),
            ),
        ] {
            ok(server, method, path, body)?;
        }
        let st = server.state.upgrade().unwrap();
        // the saved configuration, with providers on loopback allowed
        let config = st.models().unwrap().config.clone();
        st.set_models(Some(Arc::new(sparkles_runtime::models::Models::new(
            config,
            Default::default(),
            OutboundPolicy {
                allow_private: true,
                ..Default::default()
            },
        ))));
        // the extraction needs a class and a predicate in the dataset
        st.catalog.get("main").unwrap().load_str(
            "<urn:ann> a <urn:Person> ; <urn:leads> <urn:payments> . <urn:payments> a <urn:Team> .",
            sparkles::io::RdfFormat::Turtle,
        )?;
        let ingestions = "/api/v1/datasets/main/ai/ingestions";
        let document = json!({"text": "Ann leads the payments team.", "format": "text/plain"});
        let task = ok(server, Method::POST, ingestions, document)?;
        let id = task["id"].as_str().unwrap();
        let task = ok(
            server,
            Method::GET,
            &format!("{ingestions}/{id}?wait=30"),
            Value::Null,
        )?;
        anyhow::ensure!(task["status"] == "awaiting-confirmation", "{task}");
        Ok(ingest::runtime(&st).get(id).unwrap())
    }
}

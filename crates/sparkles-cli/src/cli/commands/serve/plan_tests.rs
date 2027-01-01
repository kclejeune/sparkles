use super::*;
use clap::FromArgMatches;

fn plan(args: &[&str]) -> Result<Value> {
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(crate::THREAD_STACK)
            .spawn_scoped(scope, || parse(args))
            .unwrap()
            .join()
            .unwrap()
    })
}

fn parse(args: &[&str]) -> Result<Value> {
    let m = crate::cli::command().try_get_matches_from(
        ["sparkles", "serve", "--dry-run"]
            .into_iter()
            .chain(args.iter().copied()),
    )?;
    let serve = m.subcommand_matches("serve").unwrap();
    let mut cli = crate::Cli::from_arg_matches(&m)?;
    compile(&mut cli, serve, false, false)
}

#[test]
fn included_policies_and_restart_report_commit_together() {
    std::thread::Builder::new()
        .stack_size(crate::THREAD_STACK)
        .spawn(|| {
            use sparkles_runtime::{reload::Sources, state::AppState};
            let d = tempfile::tempdir().unwrap();
            let root = d.path().join("root.json");
            let first = d.path().join("first.yaml");
            let next = d.path().join("next.yaml");
            let data = d.path().join("data");
            let write = |file: &str, port: u16| {
                std::fs::write(
                    &root,
                    json!({"version":1,"include":[file],"server":{"data":data,"port":port}})
                        .to_string(),
                )
                .unwrap();
            };
            write("first.yaml", 3030);
            std::fs::write(&first, "version: 1\nsettings: {datasets: {before: {}}}").unwrap();
            let m = crate::cli::command()
                .try_get_matches_from(["sparkles", "serve", "--config", root.to_str().unwrap()])
                .unwrap();
            let mut cli = crate::Cli::from_arg_matches(&m).unwrap();
            let plan = compile(
                &mut cli,
                m.subcommand_matches("serve").unwrap(),
                false,
                false,
            )
            .unwrap();
            let crate::Cmd::Serve(args) = cli.cmd else {
                unreachable!()
            };
            let mut st = AppState::new(&data, Default::default(), Duration::from_secs(1)).unwrap();
            st.rate_limit = Some(Arc::new(
                ratelimit::RateLimiter::new(&Default::default()).unwrap(),
            ));
            settings::server::start_with(&mut st, None, &args.models, &args.inline).unwrap();
            let st = Arc::new(st);
            let sources = Arc::new(Sources {
                root: Some(resolver(m, &plan, &args)),
                watched: config_watch::Paths::new(args.reloadable_files().unwrap()),
                ..Default::default()
            });
            let runtime = tokio::runtime::Builder::new_current_thread()
                .thread_stack_size(crate::THREAD_STACK)
                .enable_all()
                .build()
                .unwrap();
            let reload = || runtime.block_on(sources.clone().reload(st.clone()));
            let status = || st.settings.status_json(&st);
            write("next.yaml", 3031);
            std::fs::write(
                &next,
                "version: 1\nsettings: {datasets: {after: {}}}\nrateLimits: {unknown: 1}",
            )
            .unwrap();
            assert!(reload().is_err());
            assert_eq!(status()["declared"], json!(["before"]));
            assert_eq!(status()["pendingRestartFields"], json!([]));
            assert!(sources.watched.current().contains(&first));
            std::fs::write(
                &next,
                "version: 1\nsettings: {datasets: {after: {}}}\nrateLimits: {maxKeys: 10}",
            )
            .unwrap();
            assert_eq!(reload().unwrap(), 1);
            assert_eq!(status()["declared"], json!(["after"]));
            assert_eq!(status()["pendingRestartFields"], json!(["server.port"]));
            std::fs::write(
                &next,
                "version: 1\nsettings: {datasets: {after: {}}}\ndashboards: {provisioning: {dirs: [boards]}}",
            )
            .unwrap();
            assert_eq!(reload().unwrap(), 2);
            assert_eq!(
                status()["pendingRestartFields"],
                json!(["dashboards", "server.port"])
            );
            assert_eq!(sources.watched.current(), [root.clone(), next.clone()]);
            std::fs::write(&next, "version: 1\nmodels: {unknown: 1}").unwrap();
            write("next.yaml", 3030);
            assert!(reload().is_err());
            assert_eq!(
                status()["pendingRestartFields"],
                json!(["dashboards", "server.port"])
            );
            std::fs::write(&next, "version: 1").unwrap();
            assert_eq!(reload().unwrap(), 3);
            assert_eq!(status()["pendingRestartFields"], json!([]));
            assert_eq!(status()["declared"], json!([]));
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn deployment_limits_are_optional_typed_and_lockable() {
    let root = tempfile::tempdir().unwrap();
    let input = root.path().join("deployment.json");
    let path = input.to_str().unwrap();
    let args = ["--deployment", path];
    std::fs::write(&input, r#"{"version":1}"#).unwrap();
    let mut expected = plan(&[]).unwrap();
    // Even an empty document can gain live declarations on the next reload.
    expected["files"] = json!([path]);
    expected["server"]["watchConfig"] = json!(cfg!(unix));
    assert_eq!(plan(&args).unwrap(), expected);
    let limits = json!({
        "maxRows": 7, "maxRowsProduced": 0, "maxResultMb": 5,
        "maxUpdateBodyMb": 6, "maxUploadMb": 9, "maxDecompressedMb": 11,
        "classifyMemoryMb": 22, "maxOntologyTriples": 13,
        "maxDatasetMb": 8, "maxMemDatasetMb": 12, "minFreeDiskMb": 0,
        "maxTasks": 3, "maxClones": 1, "openThreads": 2,
        "querySpillMb": 33, "spillMaxMb": 45, "queryAdmissionWait": 0.25,
        "streamIdleTimeout": 0.5, "streamTransferTimeout": 8.0,
        "updateTimeout": 1.5, "maxTimeout": 22.0, "cacheMb": 9,
        "vectorMemoryMb": 7, "geoMb": 8, "maxLiveQueries": 3, "memoryProfile":"small"
    });
    std::fs::write(
        &input,
        json!({"version":1,"server":limits,
            "pinned":["maxRows","cacheMb"]})
        .to_string(),
    )
    .unwrap();
    let resolved = plan(&args).unwrap();
    for (k, v) in limits.as_object().unwrap() {
        assert_eq!(resolved["server"][k], *v, "{k}");
        assert_eq!(resolved["provenance"][k], format!("config:{path}"), "{k}");
    }
    assert_eq!(resolved["memory"]["blockCacheBytes"], 9 << 20);
    assert_eq!(resolved["memory"]["queryMemoryMb"], 1024);
    for flag in ["--max-rows", "--cache-mb"] {
        assert!(
            plan(&["--deployment", path, flag, "2"])
                .unwrap_err()
                .to_string()
                .contains("pinned")
        );
    }
    let over = plan(&["--deployment", path, "--max-rows", "7", "--max-tasks", "4"]).unwrap();
    assert_eq!(over["server"]["maxTasks"], 4);
    assert_eq!(over["provenance"]["maxTasks"], "cli:--max-tasks");
}

#[test]
fn effective_provenance_names_the_file_of_each_merged_entry() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root.json");
    let child = dir.path().join("team/common.yaml");
    std::fs::create_dir(child.parent().unwrap()).unwrap();
    let fragment = |name: &str| {
        json!({
            "version": 1,
            "instances": {name: {"kind":"embedded","environment":"local","dataDir":"db"}},
            "models": {"providers": {name: {"kind":"ollama","endpoint":"http://127.0.0.1:11434"}}},
            "sources": {"registries": {name: {"kind":"obo-foundry","endpoint":"https://example.org/registry"}}},
            "connections": {"connections": {name: {"kind":"s3","bucket":name}}},
            "settings": {
                "datasets": {name: {"prefixes":{"ex":"https://example.org/"}}},
                "defaults": {"prefixes": {name: format!("https://example.org/{name}/")}}
            }
        })
    };
    let mut first = fragment("local");
    first["include"] = json!(["team/common.yaml"]);
    std::fs::write(&root, first.to_string()).unwrap();
    let mut second = fragment("team");
    // This name also spells the path of the prefixes field of dataset local.
    second["settings"]["datasets"]["local.prefixes"] = json!({"locked":["assistant.send"]});
    second["settings"]["server"] = json!({"locked":["models.providers.team"]});
    std::fs::write(&child, second.to_string()).unwrap();

    let args = ["--config", root.to_str().unwrap()];
    let shown = effective(plan(&args).unwrap(), Layout::Native).unwrap();
    let sources = &shown["provenance"];
    for (name, file) in [("local", &root), ("team", &child)] {
        let expected = json!(format!("config:{}", file.display()));
        for leaf in [
            format!("instances.{name}.kind"),
            format!("instances.{name}.dataDir"),
            format!("models.providers.{name}.kind"),
            format!("models.providers.{name}.endpoint"),
            format!("sources.registries.{name}.endpoint"),
            format!("connections.connections.{name}.bucket"),
            format!("settings.datasets.{name}.prefixes.ex"),
            format!("settings.defaults.prefixes.{name}"),
        ] {
            assert_eq!(sources[&leaf], expected, "{leaf}");
        }
    }
    let expected = json!(format!("config:{}", child.display()));
    for leaf in [
        r"settings.datasets.local\.prefixes.locked[0]",
        "settings.server.locked[0]",
    ] {
        assert_eq!(sources[leaf], expected, "{leaf}");
    }

    // An override replaces the merged section and the sources of its entries.
    let file = dir.path().join("override.json");
    std::fs::write(&file, "{}").unwrap();
    let overridden = plan(&[&args[..], &["--settings", file.to_str().unwrap()]].concat()).unwrap();
    let shown = effective(overridden, Layout::Native).unwrap();
    let sources = shown["provenance"].as_object().unwrap();
    assert_eq!(sources["settings"], "cli:--settings");
    assert!(!sources.keys().any(|key| key.starts_with("settings.")));
    assert_eq!(sources["models.providers.team.kind"], expected);
}

#[test]
fn provenance_separates_dotted_names_from_nested_fields() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root.json");
    let child = dir.path().join("child.json");
    let iri = "https://example.org/";
    std::fs::write(
        &root,
        json!({
            "version": 1,
            "include": ["child.json"],
            "settings": {"datasets": {"local": {"prefixes": {"ex": iri, "a.b": iri}}}},
            "rateLimits": {"datasets": {"team.one": {"query": {"rate": "1/s"}}}}
        })
        .to_string(),
    )
    .unwrap();
    // Without escaping, the first name spells the path of prefix ex of dataset
    // local, and the second one the escaped form of the first.
    let names = [
        "local.prefixes.ex",
        r"local\.prefixes\.ex",
        "local.prefixes[0]",
    ];
    std::fs::write(
        &child,
        json!({
            "version": 1,
            "settings": {"datasets": {(names[0]): {}, (names[1]): {}, (names[2]): {}}}
        })
        .to_string(),
    )
    .unwrap();

    let args = [
        "--config",
        root.to_str().unwrap(),
        "--rate-limit",
        "update@team.one=2/s",
    ];
    let from = |file: &PathBuf| format!("config:{}", file.display());
    let entries = [
        r"settings.datasets.local\.prefixes\.ex",
        r"settings.datasets.local\\\.prefixes\\\.ex",
        r"settings.datasets.local\.prefixes\[0]",
    ];
    let compiled = plan(&args).unwrap();
    let shown = effective(compiled.clone(), Layout::Native).unwrap();
    for name in names {
        assert_eq!(shown["settings"]["datasets"][name], json!({}), "{name}");
    }
    for sources in [&compiled["provenance"], &shown["provenance"]] {
        for entry in entries {
            assert_eq!(sources[entry], from(&child), "{entry}");
        }
        assert_eq!(
            sources[r"rateLimits.datasets.team\.one.update"],
            "cli:--rate-limit"
        );
    }
    let sources = &shown["provenance"];
    for (leaf, source) in [
        ("settings.datasets.local.prefixes.ex", from(&root)),
        (r"settings.datasets.local.prefixes.a\.b", from(&root)),
        (r"rateLimits.datasets.team\.one.query.rate", from(&root)),
        (
            r"rateLimits.datasets.team\.one.update.rate",
            "cli:--rate-limit".into(),
        ),
    ] {
        assert_eq!(sources[leaf], source, "{leaf}");
    }
}

#[test]
fn deployment_checks_retained_and_total_pool_capacity() {
    let root = tempfile::tempdir().unwrap();
    let input = root.path().join("deployment.json");
    let args = ["--deployment", input.to_str().unwrap()];
    let half = 1_u64 << 43; // 2^63 bytes in MiB.
    for (server, message) in [
        (json!({"cacheMb": half, "resultCacheMb": half}), "retained"),
        (json!({"cacheMb": half, "vectorMemoryMb": half}), "retained"),
        #[cfg(feature = "geo")]
        (json!({"cacheMb": half, "geoMb": half}), "retained"),
        #[cfg(feature = "reasoning")]
        (
            json!({"cacheMb": half, "derivedTableCacheMb": half}),
            "retained",
        ),
        (
            json!({"cacheMb": half, "totalQueryMemoryMb": half}),
            "combined",
        ),
    ] {
        std::fs::write(&input, json!({"version":1,"server":server}).to_string()).unwrap();
        let error = plan(&args).unwrap_err().to_string();
        assert!(
            error.contains(message) && error.contains("overflow"),
            "{error}"
        );
    }
    // An explicit zero disables the pool, so startup has no retained allowance.
    std::fs::write(
        &input,
        json!({"version":1,"server":{
            "cacheMb":half, "resultCacheMb":half, "totalQueryMemoryMb":0
        }})
        .to_string(),
    )
    .unwrap();
    assert!(plan(&args).unwrap()["memory"]["poolBytes"].is_null());
}

#[test]
fn deployment_rejects_positional_server_limits() {
    let root = tempfile::tempdir().unwrap();
    let input = root.path().join("deployment.json");
    // Serde would assign the 35th element to formatTimeout even without fmt.
    let mut server = vec![Value::Null; 34];
    server.push(json!(1.5));
    std::fs::write(&input, json!({"version":1,"server":server}).to_string()).unwrap();
    let error = plan(&["--deployment", input.to_str().unwrap()])
        .unwrap_err()
        .to_string();
    assert!(error.contains("server must be an object"), "{error}");
}

#[test]
fn deployment_limits_and_schema_follow_server_features() {
    let root = tempfile::tempdir().unwrap();
    let input = root.path().join("deployment.json");
    let schema = schema();
    let properties = &schema["$defs"]["Server"]["properties"];
    for (key, enabled) in [
        ("backupMaxTasks", cfg!(feature = "backup")),
        ("formatMaxMb", cfg!(feature = "fmt")),
        ("formatMemoryMb", cfg!(feature = "fmt")),
        ("formatTimeout", cfg!(feature = "fmt")),
        ("reasonThreads", cfg!(feature = "reasoning")),
        ("derivedTableCacheMb", cfg!(feature = "reasoning")),
    ] {
        assert_eq!(properties.get(key).is_some(), enabled, "{key}");
        std::fs::write(&input, json!({"version":1,"server":{(key):3}}).to_string()).unwrap();
        let mut docs = Documents::read(std::slice::from_ref(&input)).unwrap();
        sparkles_runtime::config::deployment::client(&mut docs, false).unwrap();
        let result = plan(&["--deployment", input.to_str().unwrap()]);
        if enabled {
            assert_eq!(result.unwrap()["server"][key].as_f64(), Some(3.0), "{key}");
        } else {
            let error = result.unwrap_err().to_string();
            assert!(
                error.contains("invalid deployment") && error.contains(key),
                "{error}"
            );
        }
    }
}

#[test]
fn deployment_refuses_bad_limits_before_startup() {
    let root = tempfile::tempdir().unwrap();
    let input = root.path().join("deployment.json");
    for invalid in [
        json!({"maxRows":-1}),
        json!({"maxRow":2}),
        json!({"maxTasks":1.5}),
        json!({"maxDatasetMb":1_u64<<44}),
        json!({"streamTransferTimeout":0}),
        json!({"streamIdleTimeout":-1}),
        json!({"openThreads":0}),
        json!({"idleUnload":0}),
        json!({"classifyMemoryMb":0}),
        json!({"viewThreads":0}),
        json!({"spillMaxMb":0}),
        json!({"queryAdmissionWait":-0.1}),
        json!({"updateTimeout":1e30}),
    ] {
        std::fs::write(&input, json!({"version":1,"server":invalid}).to_string()).unwrap();
        assert!(
            plan(&["--deployment", input.to_str().unwrap()]).is_err(),
            "{invalid}"
        );
    }
}

#[test]
fn deployment_and_fuseki_share_one_read_only_plan() {
    let root = tempfile::tempdir().unwrap();
    let input = root.path().join("deployment.json");
    let data = root.path().join("absent");
    let fuseki = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../testsuite/fuseki/jena/examples/config-1-mem.ttl");
    std::fs::write(&input,json!({
            "version":1,"server":{"data":data,"fusekiConfig":fuseki,"watchConfig":true,"port":3100,"readiness":"requireAll"},
            "datasets":[{"name":"scratch","storage":"memory"}],"pinned":["readiness"]
        }).to_string()).unwrap();
    let path = input.to_str().unwrap();
    let result = plan(&[
        "--deployment",
        path,
        "--port",
        "3030",
        "--watch-config=false",
        "--model-secret",
        "hidden=env:DO_NOT_PRINT",
    ])
    .unwrap();
    assert_eq!(result["datasets"]["dataset"]["storage"], "memory");
    assert_eq!(result["datasets"]["scratch"]["storage"], "memory");
    assert_eq!(result["server"]["port"], 3030);
    assert_eq!(result["provenance"]["port"], "cli:--port");
    assert_eq!(result["server"]["watchConfig"], false);
    assert_eq!(result["server"]["readiness"], "requireAll");
    assert_eq!(result["provenance"]["totalQueryMemoryMb"], "default");
    assert!(!result.to_string().contains("DO_NOT_PRINT"));
    assert!(plan(&["--deployment", path, "--ready-ignore-failed"]).is_err());
    assert!(plan(&["--deployment", path, "--mem", "dataset"]).is_err());
    assert!(!data.exists());
}

#[cfg(feature = "backup")]
#[test]
fn a_segment_tier_is_checked_like_a_start_and_not_watched() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("tier.toml");
    let data = root.path().join("absent");
    let id = "5b0e6a5c-2f0f-4c37-9d3a-3c8a4c7f7d10";
    let write = |id: &str, more: &str| {
        let text = format!(
            "version = 1\ncache_mb = 64\n[backend]\ntype = \"s3\"\nid = \"{id}\"\n\
                 bucket = \"segments\"\n{more}\n"
        );
        std::fs::write(&file, text).unwrap();
    };
    let tier = file.to_str().unwrap();
    let args = [
        "--data-dir",
        data.to_str().unwrap(),
        "--segment-tier-config",
        tier,
    ];
    // Credentials are read at the start, so a dry run does not need them.
    let keys = root.path().join("keys.json").display().to_string();
    write(
        id,
        &format!("credentials = {{ source = \"file\", path = {keys:?} }}"),
    );
    let p = plan(&args).unwrap();
    assert_eq!(p["references"]["segmentTierConfig"], tier);
    assert_eq!(p["files"], json!([tier]));
    assert_eq!(p["server"]["watchConfig"], false);
    assert!(!data.exists());
    let settings = root.path().join("rate.json");
    std::fs::write(&settings, "{}").unwrap();
    let with_limits = [
        &args[..],
        &["--rate-limit-config", settings.to_str().unwrap()],
    ];
    let p = plan(&with_limits.concat()).unwrap();
    assert_eq!(p["server"]["watchConfig"], cfg!(unix));
    for (id, more) in [
        ("00000000-0000-0000-0000-000000000000", ""),
        (id, "prefix = \"a/../b\""),
        (id, "endpoint = \"minio:9000\""),
        (id, "endpoint = \"http://minio:9000\""),
    ] {
        write(id, more);
        let error = plan(&args).unwrap_err().to_string();
        assert!(error.contains("segment tier"), "{more}: {error}");
    }
}

#[cfg(all(feature = "text", feature = "geo", feature = "shacl"))]
#[test]
fn index_and_guard_sources_are_checked_without_installing() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("deployment.json");
    let guard = root.path().join("guard.json");
    let data = root.path().join("absent");
    std::fs::write(
        &guard,
        r#"{"mode":"reject","shapes":{"source":"shapes.ttl"}}"#,
    )
    .unwrap();
    let input = json!({
        "version":1, "server":{"data":data},
        "datasets":[{"name":"demo","storage":"memory","text":"default","geo":"default","guard":{"file":guard}}]
    });
    std::fs::write(&file, input.to_string()).unwrap();
    let args = ["--deployment", file.to_str().unwrap()];
    assert!(plan(&args).is_err());
    std::fs::write(
        root.path().join("shapes.ttl"),
        "<urn:S> a <http://www.w3.org/ns/shacl#NodeShape> .",
    )
    .unwrap();
    let p = plan(&args).unwrap();
    assert_eq!(
        p["datasetSources"]["demo"],
        format!("config:{}", file.display())
    );
    assert_eq!(
        p["datasets"]["demo"]["guard"],
        input["datasets"][0]["guard"]
    );
    assert_eq!(p["datasets"]["demo"]["text"], "default");
    assert!(!data.exists());
}

#[test]
fn deployment_environment_and_flags_respect_locks() {
    const CHILD: &str = "SPARKLES_TEST_DEPLOYMENT";
    if std::env::var_os(CHILD).is_some() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("test.json");
        let path = file.to_str().unwrap();
        std::fs::write(
            &file,
            r#"{"version":1,"server":{"port":3100,"streamIdleTimeout":7}}"#,
        )
        .unwrap();
        let p = plan(&["--deployment", path]).unwrap();
        assert_eq!(p["server"]["port"], 3200);
        assert_eq!(p["provenance"]["port"], "env:SPARKLES_PORT");
        assert_eq!(
            p["provenance"]["streamIdleTimeout"],
            "env:SPARKLES_STREAM_IDLE_TIMEOUT"
        );
        assert_eq!(p["server"]["streamIdleTimeout"], 3.5);
        assert_eq!(p["memory"]["overrides"], json!({}));
        std::fs::write(
            &file,
            r#"{"version":1,"server":{"port":3100},"pinned":["port"]}"#,
        )
        .unwrap();
        assert!(plan(&["--deployment", path]).is_err());
        let p = plan(&[
            "--deployment",
            path,
            "--port",
            "3100",
            "--query-memory-mb",
            "0",
        ])
        .unwrap();
        assert_eq!(p["provenance"]["port"], "cli:--port");
        assert_eq!(p["memory"]["overrides"], json!({"queryMemoryMb":0}));
        return;
    }
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .arg("deployment_environment_and_flags_respect_locks")
        .env(CHILD, "1")
        .env("SPARKLES_PORT", "3200")
        .env("SPARKLES_STREAM_IDLE_TIMEOUT", "3.5")
        .status()
        .unwrap();
    assert!(status.success());
}

/// A root document that includes `team/child.yaml`, which declares `dir`.
fn declare_dashboards(root: &std::path::Path, dir: &std::path::Path, pinned: Value) -> String {
    let file = root.join("root.json");
    std::fs::create_dir_all(root.join("team/boards")).unwrap();
    std::fs::write(
        &file,
        json!({"version":1,"include":["team/child.yaml"],"pinned":pinned}).to_string(),
    )
    .unwrap();
    std::fs::write(
        root.join("team/child.yaml"),
        json!({"version":1,"dashboards":{"provisioning":{"dirs":[dir]}}}).to_string(),
    )
    .unwrap();
    file.to_str().unwrap().to_owned()
}

#[test]
fn dashboard_directories_resolve_against_the_declaring_file() {
    let root = tempfile::tempdir().unwrap();
    let declare = |dir: &str, pinned: Value| declare_dashboards(root.path(), dir.as_ref(), pinned);
    let file = declare("boards", json!([]));
    let boards = root.path().join("team/boards");
    let p = effective(plan(&["--config", &file]).unwrap(), Layout::Native).unwrap();
    assert_eq!(p["dashboards"], json!({"provisioning":{"dirs":[boards]}}));
    assert_eq!(
        p["provenance"]["dashboards.provisioning.dirs[0]"],
        format!("config:{}", root.path().join("team/child.yaml").display())
    );
    assert!(plan(&[]).unwrap().get("dashboards").is_none());
    declare("absent", json!([]));
    let error = plan(&["--config", &file]).unwrap_err().to_string();
    let absent = root.path().join("team/absent");
    assert_eq!(
        error,
        format!("missing dashboard directory {}", absent.display())
    );
    std::fs::write(&file, r#"{"version":1,"pinned":["dashboards"]}"#).unwrap();
    let error = plan(&["--config", &file]).unwrap_err().to_string();
    assert!(error.contains("dashboards has no value"), "{error}");
}

#[test]
fn dashboard_flags_override_the_document_unless_pinned() {
    let root = tempfile::tempdir().unwrap();
    let other = root.path().join("other");
    std::fs::create_dir(&other).unwrap();
    let other = other.to_str().unwrap();
    let boards = root.path().join("team/boards");
    let boards = boards.to_str().unwrap();
    let file = declare_dashboards(root.path(), "boards".as_ref(), json!([]));
    let p = plan(&[
        "--config",
        &file,
        "--dashboard-dir",
        other,
        "--dashboard-dir",
        boards,
    ])
    .unwrap();
    assert_eq!(
        p["dashboards"]["provisioning"]["dirs"],
        json!([other, boards])
    );
    assert_eq!(p["provenance"]["dashboards"], "cli:--dashboard-dir");
    let error = plan(&["--dashboard-dir", &format!("{other}/absent")])
        .unwrap_err()
        .to_string();
    assert!(error.contains("missing dashboard directory"), "{error}");

    declare_dashboards(root.path(), "boards".as_ref(), json!(["dashboards"]));
    let error = plan(&["--config", &file, "--dashboard-dir", other])
        .unwrap_err()
        .to_string();
    assert!(error.contains("pinned setting dashboards"), "{error}");
    // Another spelling of the declared directory is the same value.
    for same in [boards, &format!("{other}/../team/boards")] {
        plan(&["--config", &file, "--dashboard-dir", same]).unwrap();
    }
}

#[test]
fn dashboard_environment_ranks_between_flags_and_the_document() {
    const CHILD: &str = "SPARKLES_TEST_DASHBOARDS";
    const NAME: &str = "dashboard_environment_ranks_between_flags_and_the_document";
    if let Some(mode) = std::env::var_os(CHILD) {
        if mode == "absent" {
            // A file that declares a valid directory does not hide the missing one.
            let root = tempfile::tempdir().unwrap();
            let file = declare_dashboards(root.path(), "boards".as_ref(), json!([]));
            for args in [&[][..], &["--config", &file]] {
                let error = plan(args).unwrap_err().to_string();
                assert!(error.contains("missing dashboard directory"), "{error}");
            }
            return;
        }
        let root = PathBuf::from(mode);
        let ambient = root.join("ambient");
        let boards = root.join("team/boards");
        let file = declare_dashboards(&root, "boards".as_ref(), json!([]));
        let p = effective(plan(&["--config", &file]).unwrap(), Layout::Native).unwrap();
        assert_eq!(p["dashboards"]["provisioning"]["dirs"], json!([ambient]));
        assert_eq!(
            p["provenance"]["dashboards.provisioning.dirs[0]"],
            "env:SPARKLES_DASHBOARD_DIRS"
        );
        let p = plan(&[]).unwrap();
        assert_eq!(p["provenance"]["dashboards"], "env:SPARKLES_DASHBOARD_DIRS");
        let flag = [
            "--config",
            &file,
            "--dashboard-dir",
            boards.to_str().unwrap(),
        ];
        let p = plan(&flag).unwrap();
        assert_eq!(p["dashboards"]["provisioning"]["dirs"], json!([boards]));
        assert_eq!(p["provenance"]["dashboards"], "cli:--dashboard-dir");
        // A pin compares the value that would win.
        declare_dashboards(&root, "boards".as_ref(), json!(["dashboards"]));
        let error = plan(&["--config", &file]).unwrap_err().to_string();
        assert!(error.contains("pinned setting dashboards"), "{error}");
        plan(&flag).unwrap();
        declare_dashboards(&root, "../ambient".as_ref(), json!(["dashboards"]));
        plan(&["--config", &file]).unwrap();
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let ambient = root.path().join("ambient");
    std::fs::create_dir(&ambient).unwrap();
    for (mode, dirs) in [
        (root.path(), ambient.clone()),
        ("absent".as_ref(), root.path().join("absent")),
    ] {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .arg(NAME)
            .env(CHILD, mode)
            .env("SPARKLES_DASHBOARD_DIRS", dirs)
            .status()
            .unwrap();
        assert!(status.success());
    }
}

#[test]
fn refuses_unknown_versions_bad_references_and_two_writers() {
    let root = tempfile::tempdir().unwrap();
    let input = root.path().join("deployment.json");
    std::fs::write(&input, r#"{"version":2}"#).unwrap();
    assert!(plan(&["--deployment", input.to_str().unwrap()]).is_err());
    assert!(plan(&["--mount", "one=shared", "--mount", "two=other/../shared"]).is_err());
    assert!(plan(&["--rate-limit-config", "missing-policy.json"]).is_err());
    assert!(plan(&["--require-all-datasets", "--ready-ignore-failed"]).is_err());
    assert!(plan(&["--validate", "ds=missing-guard.json"]).is_err());
    assert!(plan(&["--mem", "ds", "--validate", "ds"]).is_err());
    #[cfg(feature = "fmt")]
    assert!(plan(&["--format-timeout", "0"]).is_err());
    assert!(plan(&["--host", "0.0.0.0"]).is_err());
}

//! Exercise both catalog targets with a private, checksum-pinned origin.
use crate::common;
use serde_json::{Value, json};
use sparkles_runtime::resources::{Resources, recipe};
use std::{fs, path::Path};

const DATA: &str = "<urn:s> <urn:p> <urn:o> .\n";

fn ok(dir: &Path, args: &[&str]) -> Value {
    let result = common::cli_isolated_in(dir)
        .args(args)
        .env_remove("SPARKLES_TOKEN")
        .env_remove("SPARKLES_SERVER")
        .output()
        .unwrap();
    common::assert_success(&result, args);
    assert!(!common::stderr(&result).contains('\r'));
    serde_json::from_slice(&result.stdout).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn catalog_local_and_remote_search_fetch_install() {
    use axum::{
        Router,
        http::{HeaderMap, header},
        routing::get,
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let file = format!("{origin}/data.nt");
    let registry = json!({
        "@context": "http://obofoundry.github.io/registry/context.jsonld",
        "ontologies": [{"id":"x"},{"id":"go","title":"Gene Ontology","ontology_purl":file}]
    });
    let app = Router::new()
        .route("/data.nt", get(|| async { DATA }))
        .route(
            "/registry",
            get(move |headers: HeaderMap| async move {
                let accept = headers[header::ACCEPT].to_str().unwrap();
                assert!(accept.split(',').any(|value| matches!(
                    value.trim(),
                    "*/*" | "application/*" | "application/ld+json"
                )));
                (
                    [(header::CONTENT_TYPE, "application/ld+json")],
                    registry.to_string(),
                )
            }),
        );
    let fixture = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    for remote in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        ok(
            dir,
            &[
                "dataset",
                "create",
                "books",
                "--data-dir",
                "data",
                "--format",
                "json",
            ],
        );
        let data = dir.join("data");
        let store = Resources::at_dir(&data);
        let source = json!({"kind":"source","title":"Gene ontology","license":"CC0-1.0"});
        let version = json!({"version":"1","distributions":[
            {"url":file,"sha256":recipe::hash(DATA.as_bytes()),"byteSize":DATA.len()}
        ]});
        store
            .admin()
            .create(
                "obo-go",
                serde_json::from_value(source).unwrap(),
                vec![serde_json::from_value(version).unwrap()],
                "test",
            )
            .unwrap();
        if !remote {
            let list = ok(
                dir,
                &["catalog", "list", "--data-dir", "data", "--format", "json"],
            );
            assert_eq!(list["resources"][0]["id"], "obo-go");
        }
        // Each vocabulary imports the previous one. The last graph and
        // prefix are visible at the root only through the middle import.
        for (id, dependency) in [
            ("vleaf", None),
            ("vmiddle", Some("vleaf")),
            ("vroot", Some("vmiddle")),
            ("vold", None),
            ("vbroken", Some("vold")),
        ] {
            let imports: Vec<_> = dependency
                .into_iter()
                .map(|resource| json!({"resource":resource,"version":"1"}))
                .collect();
            let input = json!({"kind":"vocabulary","title":id,"license":"CC0-1.0",
                "namespaces":[{"prefix":id,"iri":format!("https://example.org/{id}/")}]});
            let v = json!({"version":"1","imports":imports,
                "distributions":[{"url":file,"sha256":recipe::hash(DATA.as_bytes())}]});
            store
                .admin()
                .create(
                    id,
                    serde_json::from_value(input).unwrap(),
                    vec![serde_json::from_value(v).unwrap()],
                    "test",
                )
                .unwrap();
        }
        store.admin().retire("vold", "1", "test").unwrap();
        for (id, files) in [("zempty", json!([])), ("zunpinned", json!([{"url":file}]))] {
            store
                .admin()
                .create(
                    id,
                    serde_json::from_value(json!({"kind":"source","title":id})).unwrap(),
                    vec![
                        serde_json::from_value(json!({"version":"1","distributions":files}))
                            .unwrap(),
                    ],
                    "test",
                )
                .unwrap();
        }
        let mut sources: Value =
            serde_json::from_slice(&fs::read(data.join("resources.json")).unwrap()).unwrap();
        sources["registries"] =
            json!({"test":{"kind":"obo-foundry","endpoint":format!("{origin}/registry")}});
        fs::write(dir.join("sources.json"), sources.to_string()).unwrap();
        let mut target = vec![
            "--data-dir",
            "data",
            "--outbound-allow-private",
            "--sources-file",
            "sources.json",
        ];
        let _server;
        let url;
        if remote {
            fs::write(
                dir.join("server.json"),
                json!({"version":1,"sources":sources}).to_string(),
            )
            .unwrap();
            let (server, port) = common::ServerProcess::start(
                common::serve()
                    .current_dir(dir)
                    .args([
                        "--data-dir",
                        "data",
                        "--config",
                        "server.json",
                        "--outbound-allow-private",
                    ])
                    .env_remove("SPARKLES_AUTH_CONFIG"),
                &dir.join("server.log"),
            );
            _server = server;
            common::wait_ready(port);
            url = format!("http://127.0.0.1:{port}");
            target = vec!["--url", &url];
        }
        let run = |args: &[&str]| {
            ok(
                dir,
                &[&["catalog"][..], args, &target, &["--json"]].concat(),
            )
        };
        assert_eq!(run(&["list"])["resources"][0]["id"], "obo-go");
        let found = run(&[
            "search",
            "GENE",
            "--registry",
            "obo",
            "--license",
            "cc0",
            "--limit",
            "1",
        ]);
        assert_eq!(found["resources"][0]["id"], "obo-go");
        assert_eq!(run(&["search", "absent"])["resources"], json!([]));
        let sources = run(&["sources"]);
        assert_eq!(sources["resources"][0]["id"], "obo-go");
        let registries = sources["registries"].as_array().unwrap();
        assert_eq!(registries[0], "core");
        assert!(registries.contains(&json!("test")) && registries.contains(&json!("lov")));
        let preview = run(&["harvest", "test", "--query", "gene", "--limit", "1"]);
        assert_eq!(preview["candidates"][0]["id"], "go");
        assert_eq!(preview["candidates"][0]["distributions"][0]["url"], file);
        let plan = run(&["install", "obo-go", "--dataset", "books", "--dry-run"]);
        assert_eq!(
            plan["preview"]["plan"]["files"][0]["graph"],
            "urn:sparkles-source:obo-go"
        );
        assert_eq!(run(&["fetch", "obo-go", "--dry-run"])["dryRun"], true);
        let bundle = run(&["install", "vroot", "--dataset", "books", "--dry-run"]);
        let plan = &bundle["preview"]["plan"];
        assert_eq!(plan["files"].as_array().unwrap().len(), 3);
        for (i, id) in ["vleaf", "vmiddle", "vroot"].iter().enumerate() {
            assert_eq!(
                plan["files"][i]["graph"],
                format!("urn:sparkles-vocabulary:{id}:1")
            );
            assert_eq!(plan["prefixes"][*id], format!("https://example.org/{id}/"));
        }
        for (args, expected) in [
            (&["fetch", "zempty"][..], "no distributions"),
            (&["fetch", "zunpinned"][..], "no SHA-256 digest"),
            (
                &["install", "vbroken", "--dataset", "books"][..],
                "vold 1 is retired",
            ),
        ] {
            let result = common::cli_isolated_in(dir)
                .arg("catalog")
                .args(args)
                .args(&target)
                .args(["--dry-run", "--json"])
                .env_remove("SPARKLES_TOKEN")
                .env_remove("SPARKLES_SERVER")
                .output()
                .unwrap();
            assert!(!result.status.success(), "{args:?}");
            assert!(result.stdout.is_empty());
            let diagnostic = common::stderr(&result);
            assert!(diagnostic.contains(expected), "{diagnostic}");
        }
        let fetched = run(&["fetch", "obo-go", "--version", "1", "--quiet"]);
        assert_eq!(fetched["receipt"]["files"][0]["byteSize"], DATA.len());
        #[cfg(target_os = "linux")]
        for quiet in [false, true] {
            use std::io::Read;
            let (mut terminal, slave) = crate::pseudoterminal::open();
            let mut command = common::cli_isolated_in(dir);
            command
                .args(["catalog", "fetch", "obo-go", "--json"])
                .args(&target)
                .env_remove("RUST_LOG")
                .stderr(slave);
            if quiet {
                command.arg("--quiet");
            }
            let output = command.output().unwrap();
            drop(command);
            let mut bytes = Vec::new();
            if let Err(e) = terminal.read_to_end(&mut bytes) {
                // Linux signals EOF on the last slave close with EIO.
                assert_eq!(e.raw_os_error(), Some(libc::EIO));
            }
            let text = String::from_utf8(bytes).unwrap();
            assert!(output.status.success(), "{text}");
            assert_eq!(text.contains("connecting"), !quiet, "{text:?}");
            let receipt: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(receipt["receipt"]["version"], "1");
        }
        let installed = run(&[
            "install",
            "obo-go",
            "--dataset",
            "books",
            "--yes",
            "--quiet",
        ]);
        assert_eq!(installed["receipt"]["committed"], true, "{installed}");
        assert_eq!(
            installed["manifest"]["plan"]["files"][0]["sha256"],
            recipe::hash(DATA.as_bytes())
        );
    }
    fixture.abort();
}

#[test]
fn catalog_json_errors_and_preview_do_not_create_missing_data() {
    let temp = tempfile::tempdir().unwrap();
    let result = common::cli_isolated_in(temp.path())
        .args([
            "catalog",
            "fetch",
            "missing",
            "--data-dir",
            "absent",
            "--dry-run",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(result.stdout.is_empty());
    let diagnostic: Value = serde_json::from_slice(&result.stderr).unwrap();
    assert!(diagnostic["error"].is_string());
    assert!(!temp.path().join("absent").exists());
}

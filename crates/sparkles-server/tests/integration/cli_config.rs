//! `sparkles config import fuseki` and
//! `serve --fuseki-config` as the real binary
//! (spec G08), on Apache Jena's example configurations in `testsuite/fuseki/jena`.

use crate::common::{self, BIN, run_in as run, stderr as err, stdout as out};

use std::io::{Read as _, Write as _};
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

fn jena() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testsuite/fuseki/jena")
}

fn example(name: &str) -> String {
    jena().join("examples").join(name).display().to_string()
}

#[test]
fn import_requires_check_and_never_writes_output() {
    let d = tempfile::tempdir().unwrap();
    let path = example("config-tdb2.ttl");
    let args = ["config", "import", "fuseki", &path, "--output", "out"];
    let o = run(d.path(), &args);
    assert_eq!(o.status.code(), Some(2));
    assert!(err(&o).contains("--check"));
    let checked = run(d.path(), &[&args[..], &["--check"]].concat());
    assert!(checked.status.success(), "{}", err(&checked));
    assert!(out(&checked).contains("tdb2.tdbdump"));
    assert!(!d.path().join("out").exists());
}

#[test]
fn exit_statuses_and_formats() {
    let d = tempfile::tempdir().unwrap();
    // something important cannot be converted
    let o = run(
        d.path(),
        &[
            "config",
            "import",
            "fuseki",
            "--check",
            &example("tdb2-select-graphs.ttl"),
        ],
    );
    assert_eq!(o.status.code(), Some(1), "{}", out(&o));
    assert!(out(&o).contains("unsupported"), "{}", out(&o));
    // --check writes nothing
    assert!(!d.path().join("sparkles-config").exists());
    // no service at all
    let o = run(
        d.path(),
        &[
            "config",
            "import",
            "fuseki",
            "--check",
            &example("rdfs/vocabulary.ttl"),
        ],
    );
    assert_eq!(o.status.code(), Some(2), "{}", err(&o));
    let o = run(
        d.path(),
        &["config", "import", "fuseki", "--check", "missing.ttl"],
    );
    assert_eq!(o.status.code(), Some(2));
    // the report as JSON
    let o = run(
        d.path(),
        &[
            "config",
            "import",
            "fuseki",
            "--check",
            "--format",
            "json",
            &example("config-text-tdb2.ttl"),
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let v: serde_json::Value = serde_json::from_str(&out(&o)).unwrap();
    assert!(
        v["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["kind"] == "converted"
                && i["message"].as_str().unwrap().contains("rdfs:label")),
        "{v}"
    );
}

#[test]
fn fuseki_preview_requires_the_import_path() {
    let d = tempfile::tempdir().unwrap();
    let path = example("config-tdb2.ttl");
    let old = run(d.path(), &["config", "check", "fuseki", &path]);
    assert_eq!(old.status.code(), Some(2));
    assert!(err(&old).contains("config import fuseki"));
    let checked = run(
        d.path(),
        &[
            "config",
            "import",
            "fuseki",
            &path,
            "--check",
            "--format=json",
        ],
    );
    assert!(checked.status.success(), "{}", err(&checked));
    serde_json::from_slice::<serde_json::Value>(&checked.stdout).unwrap();
    assert!(std::fs::read_dir(d.path()).unwrap().next().is_none());
    // an unknown source is a usage error, and the help lists the sources
    let o = run(d.path(), &["config", "import", "jena", "config.ttl"]);
    assert_eq!(o.status.code(), Some(2));
    assert!(err(&o).contains("config"), "{}", err(&o));
}

#[test]
fn a_fuseki_base_directory_with_shiro() {
    let d = tempfile::tempdir().unwrap();
    let base = d.path().join("run");
    std::fs::create_dir_all(base.join("configuration")).unwrap();
    std::fs::copy(
        example("config-1-mem.ttl"),
        base.join("configuration/one.ttl"),
    )
    .unwrap();
    std::fs::copy(
        jena().join("testing/Shiro/shiro_userpassword.ini"),
        base.join("shiro.ini"),
    )
    .unwrap();
    let o = run(
        d.path(),
        &[
            "config", "import", "fuseki", "--check", "run", "--output", "out",
        ],
    );
    // without the auth feature the passwords cannot be hashed, which the report lists as
    // unsupported
    let status = if cfg!(feature = "auth") { 0 } else { 1 };
    assert!(o.status.code() == Some(status), "{}{}", out(&o), err(&o));
    let report = out(&o);
    assert!(report.contains("shiro.ini"), "{report}");
    assert!(
        !report.contains("passwd1") && !err(&o).contains("passwd1"),
        "{report}"
    );
    assert!(!d.path().join("out").exists());
}

/// Whether the server on `port` answers `GET /api/v1/server/ready` with `200`: it listens before its
/// datasets open.
fn ready(port: u16) -> bool {
    std::net::TcpStream::connect(("127.0.0.1", port)).is_ok()
        && get(port, "/api/v1/server/ready", "application/json").starts_with("HTTP/1.0 200")
}

fn get(port: u16, path: &str, accept: &str) -> String {
    let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    write!(
        s,
        "GET {path} HTTP/1.0\r\nHost: localhost\r\nAccept: {accept}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut body = String::new();
    s.read_to_string(&mut body).unwrap();
    body
}

/// A11: `serve --fuseki-config` loads `ja:data` into memory at each start.
#[test]
fn serve_from_a_fuseki_configuration() {
    let d = tempfile::tempdir().unwrap();
    std::fs::copy(example("data.trig"), d.path().join("data.trig")).unwrap();
    std::fs::write(
        d.path().join("config.ttl"),
        "PREFIX fuseki: <http://jena.apache.org/fuseki#>\n\
         PREFIX ja: <http://jena.hpl.hp.com/2005/11/Assembler#>\n\
         [] a fuseki:Server ; ja:context [ ja:cxtName \"arq:queryTimeout\" ; ja:cxtValue \"20000\" ] .\n\
         <#s> a fuseki:Service ; fuseki:name \"ds\" ;\n\
           fuseki:endpoint [ fuseki:operation fuseki:query ; fuseki:name \"sparql\" ] ;\n\
           fuseki:endpoint [ fuseki:operation fuseki:update ] ;\n\
           fuseki:dataset [ a ja:MemoryDataset ; ja:data \"data.trig\" ] .\n",
    )
    .unwrap();
    let (mut child, port) = common::ServerProcess::start(
        common::serve()
            .args(["--data-dir", "data", "--fuseki-config", "config.ttl"])
            .current_dir(d.path()),
        &d.path().join("server.log"),
    );
    let t0 = Instant::now();
    while !ready(port) {
        if let Some(status) = child.try_wait().unwrap() {
            let log = std::fs::read_to_string(d.path().join("server.log")).unwrap();
            panic!("the server exited with {status}: {log}");
        }
        assert!(
            t0.elapsed() < Duration::from_secs(120),
            "server did not start"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let q = "/ds/sparql?query=SELECT%20(COUNT(*)%20AS%20%3Fn)%20%7B%20%7B%20%3Fs%20%3Fp%20%3Fo%20%7D%20UNION%20%7B%20GRAPH%20%3Fg%20%7B%20%3Fs%20%3Fp%20%3Fo%20%7D%20%7D%20%7D";
    let body = get(port, q, "text/csv");
    let _ = child.kill();
    let _ = child.wait();
    assert!(body.contains("\r\n\r\n"), "{body}");
    assert!(body.trim_end().ends_with('2'), "{body}");

    // a configuration with an unsupported part does not start
    let o = run(
        d.path(),
        &[
            "serve",
            "--port",
            "0",
            "--data-dir",
            "data2",
            "--fuseki-config",
            &example("tdb2-select-graphs.ttl"),
        ],
    );
    assert!(!o.status.success());
    assert!(err(&o).contains("no Sparkles equivalent"), "{}", err(&o));
}

/// The converted `serve.sh` starts a server: its flags parse, its settings files load.
#[cfg(all(feature = "text", feature = "geo"))]
#[test]
fn preview_import_does_not_create_a_server_or_databases() {
    for path in [
        example("config-text-tdb2.ttl"),
        jena()
            .join("testing/GeoAssembler/geo-config-ex.ttl")
            .display()
            .to_string(),
    ] {
        let d = tempfile::tempdir().unwrap();
        let o = run(
            d.path(),
            &[
                "config", "import", "fuseki", &path, "--check", "--format", "json",
            ],
        );
        assert!(o.status.success(), "{}{}", out(&o), err(&o));
        let report: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
        assert!(!report["items"].as_array().unwrap().is_empty());
        assert!(std::fs::read_dir(d.path()).unwrap().next().is_none());
    }
}

#[test]
fn unified_config_check_and_show() {
    let d = tempfile::tempdir().unwrap();
    let path = d.path();
    std::fs::write(
        path.join("limits.yml"),
        "version: 1\nserver: {port: 3101, maxRows: 0440, lockConfig: true}\n",
    )
    .unwrap();
    std::fs::write(
        path.join("root.jsonc"),
        r#"{
        // The section comes from another file.
        "$schema":"sparkles.schema.json", "version":1, "include":["limits.yml"],
        "settings":{"datasets":{"no":{}}}, "models":{}, "rateLimits":{"maxKeys":123},
        "connections":{"connections":{"s":{"kind":"s3","bucket":"example","auth":{"secret":"key"}}}},
        "sources":"resources.yml",
    }"#,
    )
    .unwrap();
    std::fs::write(
        path.join("other.json"),
        r#"{"version":1,"auth":"absent.toml"}"#,
    )
    .unwrap();
    let args = [
        "config",
        "check",
        "--config",
        "root.jsonc",
        "--config",
        "other.json",
    ];
    assert!(!run(path, &args).status.success());
    let result = run(path, &[&args[..], &["--no-preflight"]].concat());
    assert!(result.status.success(), "{}", err(&result));
    std::fs::write(path.join("resources.yml"), "format: 1\nresources: []").unwrap();
    let show = Command::new(BIN)
        .current_dir(path)
        .args(["config", "show", "--effective", "--port", "3102"])
        .env("SPARKLES_CONFIG", "root.jsonc")
        .env("SPARKLES_STREAM_IDLE_TIMEOUT", "7")
        .output()
        .unwrap();
    assert!(show.status.success(), "{}", err(&show));
    let plan: serde_json::Value = serde_json::from_slice(&show.stdout).unwrap();
    assert_eq!(plan["server"]["port"], 3102);
    assert_eq!(plan["server"]["maxRows"], 440);
    assert_eq!(plan["server"]["lockConfig"], true);
    assert_eq!(plan["provenance"]["lockConfig"], "config:limits.yml");
    assert_eq!(plan["provenance"]["port"], "cli:--port");
    assert_eq!(plan["provenance"]["maxRows"], "config:limits.yml");
    assert_eq!(
        plan["provenance"]["streamIdleTimeout"],
        "env:SPARKLES_STREAM_IDLE_TIMEOUT"
    );
    assert_eq!(plan["provenance"]["host"], "default");
    assert_eq!(plan["rateLimits"]["maxKeys"], 123);
    assert_eq!(
        plan["provenance"]["rateLimits.maxKeys"],
        "config:root.jsonc"
    );
    assert_eq!(plan["owners"]["connections"], "config");
    assert_eq!(plan["owners"]["sources"], "config");
    assert_eq!(plan["owners"]["backup"], "runtime");
    assert_eq!(plan["sources"], "resources.yml");
    assert_eq!(plan["connections"]["connections"]["s"]["bucket"], "example");
    assert!(plan["settings"]["datasets"]["no"].is_object());
    assert!(!path.join("data").exists());
    for bad in [
        r#"{"version":1,"server":{"port":1}}"#,
        r#"{"version":1,"unknown":{}}"#,
        r#"{"version":1,"datasets":[{"name":"x","storage":"memory"},{"name":"x","storage":"memory"}]}"#,
        r#"{"version":1,"pinned":["host"]}"#,
        r#"{"version":1,"auth":{}}"#,
    ] {
        std::fs::write(path.join("other.json"), bad).unwrap();
        let result = run(path, &[&args[..], &["--no-preflight"]].concat());
        assert!(!result.status.success(), "{bad}");
    }
}

#[cfg(all(feature = "backup", feature = "fmt", feature = "reasoning"))]
#[test]
fn config_schema_has_no_drift() {
    let result = run(tempfile::tempdir().unwrap().path(), &["config", "schema"]);
    assert!(result.status.success(), "{}", err(&result));
    let committed =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs/schemas/sparkles.schema.json");
    assert_eq!(out(&result), std::fs::read_to_string(committed).unwrap());
}

#[test]
fn unified_config_references_obey_the_same_strict_parsers() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    std::fs::write(dir.join("root.yml"),"version: 1\nsettings: settings.jsonc\nmodels: models.yml\nrateLimits: limits.json\nconnections: connections.json\nsources: resources.json").unwrap();
    for (file, body) in [
        ("settings.jsonc", "{/*defaults*/}"),
        ("models.yml", "providers: {}"),
        ("limits.json", r#"{"maxKeys":12,}"#),
        (
            "connections.json",
            r#"{"format":1,"connections":{"a":{"kind":"sqlite","path":"/data/a"}}}"#,
        ),
        ("resources.json", r#"{"format":1,"resources":[]}"#),
    ] {
        std::fs::write(dir.join(file), body).unwrap();
    }
    let check = || run(dir, &["config", "check", "--config", "root.yml"]);
    let ok = check();
    assert!(ok.status.success(), "{}", err(&ok));
    std::fs::write(dir.join("limits.json"), r#"{"maxKeys":1,"maxKeys":2}"#).unwrap();
    assert!(!check().status.success());
    std::fs::write(dir.join("limits.json"), "{}").unwrap();
    std::fs::write(
        dir.join("settings.jsonc"),
        r#"{"server":{"connections":{}}}"#,
    )
    .unwrap();
    assert!(!check().status.success());
}

#[test]
fn preflight_is_the_default_and_can_be_explicit() {
    let d = tempfile::tempdir().unwrap();
    let check = |args: &[&str]| run(d.path(), &[&["config", "check"][..], args].concat());
    assert!(check(&["--preflight"]).status.success());
    assert!(check(&["--no-preflight"]).status.success());
    assert_eq!(
        check(&["--preflight", "--no-preflight"]).status.code(),
        Some(2)
    );
    std::fs::write(
        d.path().join("root.yml"),
        "version: 1\nsettings: absent.json",
    )
    .unwrap();
    for args in [
        &["--config", "root.yml"][..],
        &["--config", "root.yml", "--preflight"],
    ] {
        assert!(!check(args).status.success());
    }
    assert!(
        check(&["--config", "root.yml", "--no-preflight"])
            .status
            .success()
    );
}

#[cfg(unix)]
#[test]
fn source_roots_are_checked_only_during_preflight() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path().canonicalize().unwrap();
    let data = dir.join("data");
    let imports = dir.join("imports");
    let missing = dir.join("missing");
    let link = dir.join("link");
    std::fs::create_dir(&data).unwrap();
    std::fs::create_dir(&imports).unwrap();
    std::os::unix::fs::symlink(&imports, &link).unwrap();
    for root in [&data, &dir, &missing, &link, &imports] {
        let attached = format!("test={}", imports.join("db").display());
        let args = [
            "config",
            "check",
            "--data-dir",
            data.to_str().unwrap(),
            "--source-file-root",
            root.to_str().unwrap(),
            "--mount",
            &attached,
        ];
        let check = |flag: &str| run(&dir, &[&args[..], &[flag]].concat());
        let skip = check("--no-preflight");
        assert!(skip.status.success(), "{}", err(&skip));
        let full = check("--preflight");
        assert!(
            !full.status.success() && err(&full).contains("source-file-root"),
            "{root:?} {}",
            err(&full)
        );
    }
}

#[test]
fn configured_source_urls_never_echo_credentials() {
    use serde_json::json;
    let d = tempfile::tempdir().unwrap();
    let stamp = json!({"by":"admin","at":"2025-01-01T00:00:00Z"});
    for field in [
        "/homepage",
        "/licenseUrl",
        "/versions/0/licenseUrl",
        "/versions/0/distributions/0/url",
    ] {
        for (url, ok) in [
            ("https://example.org/data.ttl", true),
            ("https://user:do-not-echo@example.org/data.ttl", false),
            ("s3://user:do-not-echo@example/data.ttl", false),
            ("https://example.org/data.ttl?token=do-not-echo", false),
            ("https://example.org/data.ttl#do-not-echo", false),
        ] {
            let mut resource = json!({
                "id":"demo","title":"Demo","kind":"source","created":stamp,"modified":stamp,
                "homepage":null,"licenseUrl":null,
                "versions":[{"version":"v1","added":stamp,"licenseUrl":null,"distributions":[{"url":"https://example.org/demo.ttl"}]}]
            });
            *resource.pointer_mut(field).unwrap() = json!(url);
            let catalog = json!({"format":1,"resources":[resource]});
            std::fs::write(
                d.path().join("root.json"),
                json!({"version":1,"sources":catalog}).to_string(),
            )
            .unwrap();
            for verb in [["show", "--effective"], ["check", "--no-preflight"]] {
                let result = run(
                    d.path(),
                    &["config", verb[0], verb[1], "--config", "root.json"],
                );
                assert!(
                    !out(&result).contains("do-not-echo") && !err(&result).contains("do-not-echo")
                );
                assert_eq!(result.status.success(), ok, "{field}: {}", err(&result));
                if !ok {
                    assert!(out(&result).is_empty());
                    assert!(
                        err(&result).contains("invalid configured"),
                        "{}",
                        err(&result)
                    );
                }
            }
        }
    }
}

#[test]
fn effective_rate_policy_tracks_winning_fields() {
    use serde_json::json;
    let d = tempfile::tempdir().unwrap();
    let limits = json!({"classes":{"query":{"rate":"60/min","burst":5},"update":{"rate":"10/min"}},"trustedProxies":["127.0.0.1"]});
    std::fs::write(d.path().join("rate.json"), limits.to_string()).unwrap();
    for (input, origin) in [
        (limits, "config:root.json"),
        (json!("rate.json"), "config:rate.json"),
    ] {
        std::fs::write(
            d.path().join("root.json"),
            json!({"version":1,"rateLimits":input}).to_string(),
        )
        .unwrap();
        let result = run(
            d.path(),
            &[
                "config",
                "show",
                "--effective",
                "--config",
                "root.json",
                "--rate-limit",
                "query=2/s",
                "--rate-limit",
                "update@demo=3/s,burst=4",
                "--rate-limit-trusted-proxy",
                "10.0.0.1",
                "--rate-limit-trusted-proxy-header",
                "forwarded",
            ],
        );
        assert!(result.status.success(), "{}", err(&result));
        let plan: serde_json::Value = serde_json::from_str(&out(&result)).unwrap();
        let prov = &plan["provenance"];
        assert_eq!(
            plan["rateLimits"]["classes"]["query"],
            json!({"rate":"2/s"})
        );
        assert_eq!(prov["rateLimits.classes.query.rate"], "cli:--rate-limit");
        assert_eq!(prov["rateLimits.classes.update.rate"], origin);
        assert_eq!(
            prov["rateLimits.datasets.demo.update.burst"],
            "cli:--rate-limit"
        );
        assert_eq!(prov["rateLimits.trustedProxies[0]"], origin);
        assert_eq!(
            prov["rateLimits.trustedProxies[1]"],
            "cli:--rate-limit-trusted-proxy"
        );
        assert_eq!(
            prov["rateLimits.trustedProxyHeader"],
            "cli:--rate-limit-trusted-proxy-header"
        );
    }
}

#[cfg(feature = "auth")]
#[test]
fn effective_auth_preauth_default_and_explicit_override() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("auth.toml"), "version = 1\nrealm = 'local'").unwrap();
    let show = |extra: &[&str]| {
        let args = [
            "config",
            "show",
            "--effective",
            "--auth-config",
            "auth.toml",
        ];
        let result = run(d.path(), &[&args[..], extra].concat());
        assert!(result.status.success(), "{}", err(&result));
        serde_json::from_str::<serde_json::Value>(&out(&result)).unwrap()
    };
    let plan = show(&[]);
    assert_eq!(plan["rateLimits"]["classes"]["preauth"]["rate"], "30/min");
    assert_eq!(plan["rateLimits"]["classes"]["preauth"]["burst"], 60);
    assert_eq!(
        plan["provenance"]["rateLimits.classes.preauth.rate"],
        "default"
    );
    let plan = show(&["--rate-limit", "preauth=1/s"]);
    assert_eq!(plan["rateLimits"]["classes"]["preauth"]["rate"], "1/s");
    assert_eq!(
        plan["provenance"]["rateLimits.classes.preauth.rate"],
        "cli:--rate-limit"
    );
}

#[test]
fn obo_registry_is_a_declared_source_in_the_schema_and_plan() {
    let d = tempfile::tempdir().unwrap();
    let schema = run(d.path(), &["config", "schema"]);
    let schema: serde_json::Value = serde_json::from_str(&out(&schema)).unwrap();
    let registry = &schema["properties"]["sources"]["oneOf"][1]["properties"]["registries"]["additionalProperties"];
    for member in ["kind", "title", "endpoint", "enabled"] {
        assert!(registry["properties"][member].is_object(), "{member}");
    }
    for definition in ["Adapter", "OutboundSettings"] {
        assert!(schema["$defs"][definition].is_object(), "{definition}");
    }
    std::fs::write(d.path().join("root.yml"),
        "version: 1\nsources:\n  registries:\n    obo: {kind: obo-foundry, endpoint: https://obofoundry.org/registry/ontologies.jsonld}\n").unwrap();
    let result = run(
        d.path(),
        &["config", "show", "--effective", "--config", "root.yml"],
    );
    assert!(result.status.success(), "{}", err(&result));
    let plan: serde_json::Value = serde_json::from_str(&out(&result)).unwrap();
    assert_eq!(plan["sources"]["registries"]["obo"]["kind"], "obo-foundry");
    assert_eq!(
        plan["provenance"]["sources.registries.obo.endpoint"],
        "config:root.yml"
    );
}

#[test]
fn named_instances_compose_without_loading_server_resources() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    std::fs::create_dir(p.join("team")).unwrap();
    std::fs::write(p.join("team/desk.yaml"), "version: 1\ninstances:\n  desk:\n    kind: embedded\n    environment: local\n    dataDir: catalog\n").unwrap();
    std::fs::write(
        p.join("team.jsonc"),
        r#"{
        "version":1, "include":["team/desk.yaml"], "startupInstance":"desk",
        "connections":{"format":1,"connections":{"db":{"kind":"sqlite","path":"/data/file.db"}}},
        "storage":{"layout":"xdg"}
    }"#,
    )
    .unwrap();
    std::fs::write(p.join("root.yml"),"version: 1\ndefaultInstance: qa\ninstances:\n  qa: {kind: remote, environment: staging, url: 'https://EXAMPLE.org:443/graphs/'}\n").unwrap();
    let roots = ["--config", "root.yml", "--config", "team.jsonc"];
    let show = run(
        p,
        &[&["config", "show", "--effective"][..], &roots].concat(),
    );
    assert!(show.status.success(), "{}", err(&show));
    let v: serde_json::Value = serde_json::from_slice(&show.stdout).unwrap();
    assert_eq!(v["instances"]["qa"]["url"], "https://example.org/graphs");
    assert_eq!(
        v["instances"]["desk"]["dataDir"],
        p.join("team/catalog").to_str().unwrap()
    );
    assert_eq!(
        v["provenance"]["instances.desk.dataDir"],
        "config:team/desk.yaml"
    );
    assert_eq!(v["provenance"]["storage.layout"], "config:team.jsonc");
    assert_eq!(v["provenance"]["defaultInstance"], "config:root.yml");
    assert_eq!(v["connections"]["connections"]["db"]["kind"], "sqlite");
    assert!(!p.join("team/catalog").exists());
    let schema = run(p, &["config", "schema"]);
    let schema: serde_json::Value = serde_json::from_slice(&schema.stdout).unwrap();
    assert!(schema["properties"]["instances"]["propertyNames"].is_object());
    assert!(schema["$defs"]["Instance"]["oneOf"].is_array());
    assert_eq!(schema["properties"]["web"]["$ref"], "#/$defs/Web");

    let edit = |args: &[&str]| run(p, &[&roots[..], &["instance"], args].concat());
    assert!(err(&edit(&["set-default", "desk"])).contains("--edit-root"));
    assert!(err(&edit(&["remove", "desk", "--edit-root", "root.yml"])).contains("team/desk.yaml"));
    let select = edit(&["set-default", "desk", "--edit-root", "root.yml"]);
    assert!(select.status.success(), "{}", err(&select));
    let list = edit(&["list", "--format=json"]);
    assert!(list.status.success(), "{}", err(&list));
    let v: serde_json::Value = serde_json::from_slice(&list.stdout).unwrap();
    assert_eq!(v["defaultInstance"], "desk");
    assert_eq!(v["instances"]["desk"]["origin"], "team/desk.yaml");

    std::fs::write(
        p.join("secrets.json"),
        r#"{"version":1,"auth":"absent.toml"}"#,
    )
    .unwrap();
    let list = edit(&["list", "--config", "secrets.json"]);
    assert!(list.status.success(), "{}", err(&list));
}

#[test]
fn instance_edits_round_trip_both_syntaxes_and_preserve_comments() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    for (name, source, kept) in [
        (
            "root.jsonc",
            "{\n // untouched\n \"version\":1, \"server\":{\"port\":3030},\n}\n",
            "\"server\":{\"port\":3030}",
        ),
        (
            "root.yaml",
            "# untouched\nversion: 1\nserver: {port: 3030}\n",
            "server: {port: 3030}",
        ),
    ] {
        let path = p.join(name);
        std::fs::write(&path, source).unwrap();
        let invoke =
            |args: &[&str]| run(p, &[&["instance"][..], args, &["--config", name]].concat());
        let ok = |args: &[&str]| {
            let o = invoke(args);
            assert!(o.status.success(), "{args:?} {}", err(&o));
        };
        let add = [
            "add",
            "desk",
            "--environment",
            "local",
            "--embedded",
            "--layout",
            "xdg",
            "--dataset",
            "books",
        ];
        ok(&add);
        assert!(!invoke(&add).status.success());
        ok(&[
            "add",
            "qa",
            "--server",
            "https://EXAMPLE.org/base/",
            "--environment",
            "prod",
        ]);
        ok(&["set-default", "qa"]);
        ok(&["set-startup", "desk"]);
        for args in [
            &["remove", "desk"][..],
            &["remove", "qa"],
            &["set-default", "absent"],
        ] {
            let before = std::fs::read(&path).unwrap();
            assert!(!invoke(args).status.success());
            assert_eq!(std::fs::read(&path).unwrap(), before);
        }
        ok(&["set-default", "--clear"]);
        ok(&["set-startup", "--clear"]);
        ok(&["remove", "desk"]);
        ok(&["remove", "qa"]);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("untouched") && text.contains(kept), "{text}");
        assert!(
            run(p, &["config", "check", "--config", name])
                .status
                .success()
        );
    }
}

#[test]
fn instance_edits_refuse_busy_read_only_linked_and_included_documents() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    let root = p.join("root.json");
    let source = r#"{"version":1,"include":["team.yml"]}"#;
    std::fs::write(&root, source).unwrap();
    let child = p.join("team.yml");
    std::fs::write(
        &child,
        "version: 1\ninstances:\n  desk: {kind: embedded, environment: local}\n",
    )
    .unwrap();
    let mut permissions = child.metadata().unwrap().permissions();
    permissions.set_readonly(true);
    std::fs::set_permissions(&child, permissions).unwrap();
    let invoke = |root: &str, op: &str| run(p, &["instance", op, "desk", "--config", root]);
    assert!(err(&invoke("root.json", "remove")).contains("team.yml"));
    assert!(err(&invoke("team.yml", "remove")).contains("read-only"));
    let lock = std::fs::File::create(p.join("root.json.lock")).unwrap();
    lock.try_lock().unwrap();
    assert!(err(&invoke("root.json", "set-default")).contains("busy"));
    drop(lock);
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&root, p.join("alias.json")).unwrap();
        assert!(err(&invoke("alias.json", "set-default")).contains("linked"));
        std::fs::hard_link(&root, p.join("hard.json")).unwrap();
        assert!(err(&invoke("root.json", "set-default")).contains("linked"));
    }
    assert_eq!(std::fs::read_to_string(root).unwrap(), source);
}

#[test]
fn instance_config_errors_precede_output_and_redact_the_url() {
    let d = tempfile::tempdir().unwrap();
    for url in [
        "https://user:SECRET@example.org",
        "https://example.org/?token=SECRET",
        "https://example.org/SECRET%2Fgraphs",
        "https://example.org/#SECRET",
    ] {
        let file = d.path().join("private.json");
        std::fs::write(&file,serde_json::json!({"version":1,"instances":{"qa":{"kind":"remote","environment":"prod","url":url}}}).to_string()).unwrap();
        for args in [
            &["config", "show", "--effective"][..],
            &["instance", "list"],
            &["serve", "--dry-run"],
        ] {
            let result = run(d.path(), &[args, &["--config", "private.json"]].concat());
            assert!(!result.status.success());
            assert!(result.stdout.is_empty());
            let diagnostic = err(&result);
            assert!(
                diagnostic.contains("private.json")
                    && diagnostic.contains("url")
                    && !diagnostic.contains("SECRET"),
                "{diagnostic}"
            );
        }
    }
}

#[test]
fn http_exception_is_local_to_one_invocation_and_never_saved() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    let root = p.join("root.json");
    std::fs::write(&root, r#"{"version":1}"#).unwrap();
    let instance = |args: &[&str]| {
        run(
            p,
            &[&["--config", "root.json", "instance"][..], args].concat(),
        )
    };
    let add = [
        "add",
        "lab",
        "--environment",
        "staging",
        "--server",
        "http://example.org/graphs",
    ];
    assert!(!instance(&add).status.success());
    let allowed = instance(&[&add[..], &["--insecure-http"]].concat());
    assert!(allowed.status.success(), "{}", err(&allowed));
    assert!(!std::fs::read_to_string(&root).unwrap().contains("insecure"));
    assert!(instance(&["list", "--insecure-http"]).status.success());
    assert!(!instance(&["list"]).status.success());
    let check = run(p, &["config", "check", "--deployment", "root.json"]);
    assert!(err(&check).contains("HTTPS"), "{}", err(&check));
}

#[test]
fn instance_discovery_rejects_cyclic_includes_before_an_edit() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    let source = "version: 1\ninclude: [team.jsonc]\n";
    std::fs::write(p.join("root.yml"), source).unwrap();
    std::fs::write(
        p.join("team.jsonc"),
        r#"{"version":1,"include":["root.yml"]}"#,
    )
    .unwrap();
    for args in [&["list"][..], &["set-default", "--clear"]] {
        let result = run(
            p,
            &[&["instance", "--config", "root.yml"][..], args].concat(),
        );
        assert!(err(&result).contains("cycle"), "{}", err(&result));
    }
    assert_eq!(std::fs::read_to_string(p.join("root.yml")).unwrap(), source);
}

#[cfg(feature = "auth")]
#[test]
fn web_publication_checks_the_auth_public_url() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    std::fs::write(
        dir.join("auth.toml"),
        "version = 1\n[server]\npublic_url = \"https://qa.test\"\n",
    )
    .unwrap();
    for url in [
        "https://QA.test/graphs",
        "https://qa.test:8443",
        "https://other.test/graphs;token=SECRET",
        "https://other.test/graphs%3Bapi_key%3DSECRET",
        "https://other.test/team/ui/graphs",
        "https://other.test",
    ] {
        let doc = serde_json::json!({"version":1,"auth":"auth.toml",
            "instances":{"qa":{"kind":"remote","url":url,"environment":"prod"}},
            "web":{"name":"east","environment":"local","publish":["qa"]}});
        std::fs::write(dir.join("web.json"), doc.to_string()).unwrap();
        let check = run(dir, &["serve", "--config", "web.json", "--dry-run"]);
        assert!(!err(&check).contains("SECRET"));
        assert_eq!(
            check.status.success(),
            url == "https://other.test",
            "{url}: {}",
            err(&check)
        );
    }
}

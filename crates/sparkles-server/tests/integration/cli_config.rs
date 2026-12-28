//! `sparkles config import fuseki`, `sparkles config check fuseki` and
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
fn import_writes_the_output_and_reports() {
    let d = tempfile::tempdir().unwrap();
    let o = run(
        d.path(),
        &[
            "config",
            "import",
            "fuseki",
            &example("config-tdb2.ttl"),
            "--out",
            "out",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}{}", out(&o), err(&o));
    assert!(out(&o).contains("tdb2.tdbdump"), "{}", out(&o));
    let serve = std::fs::read_to_string(d.path().join("out/serve.sh")).unwrap();
    assert!(serve.contains("--loc dataset=db/dataset"), "{serve}");
    assert!(serve.contains("--union-default-graph"), "{serve}");
    let load = std::fs::read_to_string(d.path().join("out/load.sh")).unwrap();
    assert!(load.contains("tdb2.tdbdump --loc"), "{load}");
    assert!(
        load.contains("\"$SPARKLES\" load --create --loc db/dataset dataset.nq"),
        "{load}"
    );
    assert!(d.path().join("out/report.txt").is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(d.path().join("out/serve.sh"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o111, 0o111);
    }
    // a second run does not overwrite without --force
    let o = run(
        d.path(),
        &[
            "config",
            "import",
            "fuseki",
            &example("config-tdb2.ttl"),
            "--out",
            "out",
        ],
    );
    assert_eq!(o.status.code(), Some(2), "{}", err(&o));
    assert!(err(&o).contains("--force"), "{}", err(&o));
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

/// `config check` is `config import --check`: the same report and exit statuses, and
/// nothing written.
#[test]
fn check_is_import_check() {
    let d = tempfile::tempdir().unwrap();
    for (name, code) in [
        ("config-tdb2.ttl", 0),
        ("tdb2-select-graphs.ttl", 1),
        ("rdfs/vocabulary.ttl", 2),
    ] {
        let check = run(d.path(), &["config", "check", "fuseki", &example(name)]);
        let import = run(
            d.path(),
            &["config", "import", "fuseki", "--check", &example(name)],
        );
        assert_eq!(check.status.code(), Some(code), "{name}: {}", err(&check));
        assert_eq!(check.status.code(), import.status.code(), "{name}");
        assert_eq!(out(&check), out(&import), "{name}");
    }
    let o = run(
        d.path(),
        &[
            "config",
            "check",
            "fuseki",
            "--format",
            "json",
            &example("config-text-tdb2.ttl"),
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    serde_json::from_str::<serde_json::Value>(&out(&o)).unwrap();
    assert!(std::fs::read_dir(d.path()).unwrap().next().is_none());
    // an unknown source is a usage error, and the help lists the sources
    let o = run(d.path(), &["config", "import", "jena", "config.ttl"]);
    assert_eq!(o.status.code(), Some(2));
    assert!(err(&o).contains("fuseki"), "{}", err(&o));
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
        &["config", "import", "fuseki", "run", "--out", "out"],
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
    let toml = std::fs::read_to_string(d.path().join("out/auth.toml")).unwrap();
    assert!(!toml.contains("passwd1"), "{toml}");
    #[cfg(feature = "auth")]
    {
        assert!(toml.contains("$argon2id$"), "{toml}");
        let o = run(d.path(), &["auth", "check", "--config", "out/auth.toml"]);
        assert!(o.status.success(), "{}{}\n{toml}", out(&o), err(&o));
    }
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
            .args(["--data", "data", "--fuseki-config", "config.ttl"])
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
            "--data",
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
fn serve_sh_starts() {
    for (config, ds) in [
        (example("config-text-tdb2.ttl"), "dataset"),
        (
            jena()
                .join("testing/GeoAssembler/geo-config-ex.ttl")
                .display()
                .to_string(),
            "ds2",
        ),
    ] {
        let d = tempfile::tempdir().unwrap();
        let o = run(
            d.path(),
            &["config", "import", "fuseki", &config, "--out", "out"],
        );
        assert_eq!(o.status.code(), Some(0), "{}{}", out(&o), err(&o));
        let (mut child, port) = common::ServerProcess::start(
            Command::new("sh")
                .arg(d.path().join("out/serve.sh"))
                .args(["--port", "0"])
                .env("SPARKLES", BIN)
                .env("RUST_LOG", "info"),
            &d.path().join("server.log"),
        );
        let t0 = Instant::now();
        while !ready(port) {
            if let Some(status) = child.try_wait().unwrap() {
                let log = std::fs::read_to_string(d.path().join("server.log")).unwrap();
                panic!("{config}: the server exited with {status}: {log}");
            }
            assert!(
                t0.elapsed() < Duration::from_secs(120),
                "server did not start"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        let body = get(port, &format!("/api/v1/datasets/{ds}"), "application/json");
        let _ = child.kill();
        let _ = child.wait();
        assert!(
            body.starts_with("HTTP/1.0 200") || body.starts_with("HTTP/1.1 200"),
            "{body}"
        );
        assert!(
            body.contains("\"text\":{") || body.contains("\"geo\":{"),
            "{body}"
        );
        assert!(d.path().join("out/db").join(ds).is_dir(), "{config}");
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
            "--data",
            data.to_str().unwrap(),
            "--source-file-root",
            root.to_str().unwrap(),
            "--loc",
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
    assert_eq!(
        registry["oneOf"][0]["properties"]["kind"]["const"],
        "obo-foundry"
    );
    std::fs::write(d.path().join("root.yml"),
        "version: 1\nsources:\n  registries:\n    obo: {kind: obo-foundry, endpoint: https://obofoundry.org/registry/ontologies.json}\n").unwrap();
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

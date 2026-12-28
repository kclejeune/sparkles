//! Compare the two CLI spellings against real local stores.

use crate::common;
use std::path::Path;
use std::process::{Command, Output};

fn command(dir: &Path, args: &[&str]) -> Command {
    let mut cmd = common::cli_in(dir);
    cmd.args(args)
        .env_remove("SPARKLES_SERVER")
        .env_remove("RUST_LOG")
        .env_remove("RUST_BACKTRACE")
        .env_remove("RUST_LIB_BACKTRACE");
    cmd
}

fn run(dir: &Path, args: &[&str]) -> Output {
    command(dir, args).output().unwrap()
}

#[track_caller]
fn assert_code(output: &Output, code: i32) {
    common::assert_exit_code(output, code, &[]);
}

#[cfg(any(feature = "shacl", feature = "shex"))]
fn assert_same(left: &Output, right: &Output) {
    assert_eq!(left.status, right.status);
    assert_eq!(left.stdout, right.stdout);
    assert_eq!(left.stderr, right.stderr);
}

#[cfg(feature = "shacl")]
#[test]
fn validation_round_trips_with_joined_and_separate_options() {
    use serde_json::Value;
    use std::fs;

    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    fs::write(dir.join("data.ttl"), "<urn:alice> a <urn:Person> .").unwrap();
    fs::write(
        dir.join("shapes.ttl"),
        "@prefix sh: <http://www.w3.org/ns/shacl#> .
        <urn:personShape> a sh:NodeShape ; sh:targetClass <urn:Person> ;
            sh:property <urn:nameShape> .
        <urn:nameShape> a sh:PropertyShape ; sh:path <urn:name> ; sh:minCount 1 .",
    )
    .unwrap();
    assert_code(
        &run(dir, &["load", "--create", "--store", "db", "data.ttl"]),
        0,
    );
    let db = dir.join("db");
    let guard_files = [
        db.join("validation.json"),
        db.join("validation-shapes.ttl"),
        db.join("validation-status.json"),
    ];

    let joined_status = [
        "config",
        "show",
        "validation",
        "--store=db",
        "--format=json",
    ];
    let status = [
        "config",
        "show",
        "validation",
        "--store",
        "db",
        "--format",
        "json",
    ];
    let before = run(dir, &status);
    assert_code(&before, 0);
    assert_eq!(before.stdout, b"{\n  \"config\": null\n}\n");
    assert_same(&before, &run(dir, &joined_status));

    let joined_set = ["config", "set", "validation", "--store=db"];
    let set = ["config", "set", "validation", "--store", "db"];
    let run_set = |prefix: &[&str], mode| {
        let mut args = prefix.to_vec();
        args.extend(["--mode", mode, "--shapes", "shapes.ttl"]);
        run(dir, &args)
    };
    let refused = [run_set(&joined_set, "reject"), run_set(&set, "reject")];
    for output in &refused {
        assert_code(output, 1);
        assert_eq!(
            output.stderr,
            b"the data does not conform (1 blocking results); fix it or use --mode warn first\n"
        );
    }
    // The clock is the only difference permitted in the raw refusal report.
    let report = |output: &Output| {
        let json: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(json["blocking"], 1);
        assert!(json["millis"].is_u64());
        let text = std::str::from_utf8(&output.stdout).unwrap();
        text.split_inclusive('\n')
            .filter(|line| !line.trim_start().starts_with("\"millis\":"))
            .collect::<String>()
    };
    assert_eq!(report(&refused[0]), report(&refused[1]));
    assert!(guard_files.iter().all(|p| !p.exists()));

    let joined_disable = ["config", "reset", "--yes", "validation", "--store=db"];
    let disable = ["config", "reset", "--yes", "validation", "--store", "db"];
    let mut installed_configs = Vec::new();
    for (set, disable) in [
        (&joined_set[..], &joined_disable[..]),
        (&set[..], &disable[..]),
    ] {
        let output = run_set(set, "warn");
        assert_code(&output, 0);
        assert!(output.stderr.is_empty());
        let receipt = std::str::from_utf8(&output.stdout).unwrap();
        let millis = receipt
            .strip_prefix("validation on: 1 results (1 blocking) in ")
            .unwrap()
            .strip_suffix(" ms\n")
            .unwrap();
        assert!(millis.parse::<u64>().is_ok());

        let files = || guard_files.each_ref().map(|p| fs::read(p).unwrap());
        let installed = files();
        let mut config: Value = serde_json::from_slice(&installed[0]).unwrap();
        assert_eq!(config["mode"], "warn");
        assert!(config.as_object_mut().unwrap().remove("updated").is_some());
        installed_configs.push(config);

        let output = run(dir, &status);
        assert_code(&output, 0);
        assert_same(&output, &run(dir, &joined_status));
        let joined_with_set_flags = [
            "config",
            "show",
            "validation",
            "--store",
            "db",
            "--format",
            "json",
            "--mode",
            "reject",
            "--lang",
            "shacl",
            "--schema",
            "missing.shex",
        ];
        assert_code(&run(dir, &joined_with_set_flags), 2);
        assert_eq!(installed, files(), "status must not change the guard");

        let output = run(dir, disable);
        assert_code(&output, 0);
        assert_eq!(output.stdout, b"validation off\n");
        assert!(output.stderr.is_empty());
        assert!(guard_files.iter().all(|p| !p.exists()));
        assert_same(&before, &run(dir, &status));
    }
    assert_eq!(installed_configs[0], installed_configs[1]);
}

#[cfg(any(feature = "shacl", feature = "shex"))]
#[test]
fn local_target_and_argument_rejections() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    drop(sparkles::Dataset::open(dir.join("db")).unwrap());
    let server = "invalid-server-url";
    let status = ["config", "show", "validation", "--store", "db"];
    let local = command(dir, &status)
        .env("SPARKLES_SERVER", server)
        .output()
        .unwrap();
    assert_code(&local, 0);
    assert_same(
        &local,
        &run(dir, &["config", "show", "validation", "--store", "db"]),
    );

    let cases = [
        (
            "config show validation --server invalid-server-url --store untouched",
            1,
            "takes a local --store DIR",
        ),
        (
            "config reset --yes validation --store untouched --server invalid-server-url",
            1,
            "takes a local --store DIR",
        ),
        (
            "config show validation --store untouched --insecure-http",
            1,
            "takes a local --store DIR",
        ),
        (
            "config show validation --store untouched --json",
            2,
            "retired option",
        ),
        (
            "config show validation --store untouched --branch other",
            2,
            "unexpected argument '--branch'",
        ),
        (
            "config show validation --store untouched --dataset org",
            2,
            "unexpected argument '--dataset'",
        ),
        ("config set validation --store untouched", 2, "--mode"),
        (
            "config set validation --store untouched --mode warn --schema-format shexc",
            2,
            "--schema",
        ),
        (
            "config reset --yes validation --store untouched --mode warn",
            2,
            "unexpected argument",
        ),
    ];
    for (args, code, diagnostic) in cases {
        let words: Vec<_> = args.split_ascii_whitespace().collect();
        let output = command(dir, &words)
            .env("SPARKLES_SERVER", server)
            .output()
            .unwrap();
        assert_code(&output, code);
        assert!(output.stdout.is_empty());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(diagnostic), "{args}: {stderr}");
        assert!(!dir.join("untouched").exists(), "{args}");
    }
}

#[cfg(any(feature = "shacl", feature = "shex"))]
#[test]
fn invalid_guard_options_keep_store_open_error_precedence() {
    for loc in ["blocked", "existing"] {
        let results = [
            &["config", "set", "validation"][..],
            &["config", "set", "validation"][..],
        ]
        .map(|prefix| {
            let d = tempfile::tempdir().unwrap();
            let dir = d.path();
            if loc == "blocked" {
                std::fs::write(dir.join(loc), "").unwrap();
            } else {
                drop(sparkles::Dataset::open(dir.join(loc)).unwrap());
            }
            let flags = [
                "--store",
                loc,
                "--mode",
                "warn",
                "--lang",
                "shacl",
                "--schema",
                "missing.shex",
            ];
            let output = run(dir, &[prefix, &flags[..]].concat());
            assert_code(&output, 1);
            assert_eq!(dir.join(loc).is_dir(), loc == "existing");
            output
        });
        assert_same(&results[0], &results[1]);
        assert_eq!(
            String::from_utf8_lossy(&results[1].stderr).contains("SHACL takes --shapes"),
            loc == "existing"
        );
    }
}

#[cfg(all(unix, any(feature = "shacl", feature = "shex")))]
#[test]
fn inherited_server_option_keeps_clap_utf8_validation() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    drop(sparkles::Dataset::open(dir.join("legacy")).unwrap());
    let server = OsStr::from_bytes(b"\xff");
    let legacy = command(dir, &["config", "show", "validation", "--store", "legacy"])
        .env("SPARKLES_SERVER", server)
        .output()
        .unwrap();
    assert_code(&legacy, 2);
    let nested = command(dir, &["config", "show", "validation", "--store", "nested"])
        .env("SPARKLES_SERVER", server)
        .output()
        .unwrap();
    assert_code(&nested, 2);
    assert!(!dir.join("nested").exists());
}

#[cfg(any(feature = "shacl", feature = "shex"))]
#[test]
fn disable_recovers_a_broken_guard() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    drop(sparkles::Dataset::open(dir.join("db")).unwrap());
    assert_code(
        &run(dir, &["config", "show", "validation", "--store", "db"]),
        0,
    );
    let config = dir.join("db/validation.json");
    for args in [
        &["config", "reset", "--yes", "validation", "--store=db"][..],
        &["config", "reset", "--yes", "validation", "--store", "db"][..],
    ] {
        std::fs::write(&config, "not a validation config").unwrap();
        let status = run(dir, &["config", "show", "validation", "--store", "db"]);
        assert_code(&status, 1);
        assert!(status.stdout.is_empty());
        assert!(config.exists());

        let output = run(dir, args);
        assert_code(&output, 0);
        assert_eq!(output.stdout, b"validation off\n");
        assert!(!config.exists());
    }
}

#[cfg(any(
    all(feature = "shacl", not(feature = "shex")),
    all(feature = "shex", not(feature = "shacl"))
))]
#[test]
fn single_language_build_refuses_unavailable_guards() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    drop(sparkles::Dataset::open(dir.join("db")).unwrap());
    let (missing, diagnostic) = if cfg!(feature = "shacl") {
        ("shex", "built without the `shex` feature")
    } else {
        ("shacl", "built without the `shacl` feature")
    };
    for (language, diagnostic) in [
        (missing, diagnostic),
        (
            "combined",
            "combined validation needs both the `shacl` and `shex` features",
        ),
    ] {
        let flags = ["--store", "db", "--mode", "warn", "--lang", language];
        let nested = run(
            dir,
            &[&["config", "set", "validation"][..], &flags[..]].concat(),
        );
        assert_code(&nested, 1);
        assert!(nested.stdout.is_empty());
        assert!(String::from_utf8_lossy(&nested.stderr).contains(diagnostic));
        assert!(!dir.join("db/validation.json").exists());
    }
}

#[cfg(not(any(feature = "shacl", feature = "shex")))]
#[test]
fn both_routes_require_a_validation_feature() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    for args in [
        &["config", "show", "validation", "--store=db"][..],
        &["config", "show", "validation", "--store", "db"][..],
    ] {
        let output = run(dir, args);
        assert_code(&output, 2);
        assert!(
            String::from_utf8_lossy(&output.stderr)
                .contains("unrecognized subcommand 'validation'")
        );
        assert!(!dir.join("db").exists());
    }
}

//! `sparkles completions`, `sparkles man` and `sparkles openapi` as the real binary
//! (spec X03), and the CLI output and status scenarios from X12.

#[path = "cli_docs/scenarios.rs"]
mod scenarios;

use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_sparkles");

fn run(args: &[&str]) -> Output {
    Command::new(BIN).args(args).output().unwrap()
}

fn out(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

#[test]
fn completions_for_each_shell() {
    let zsh = run(&["completions", "zsh"]);
    assert!(zsh.status.success());
    assert!(out(&zsh).starts_with("#compdef sparkles"));
    for alias in ["(riot)", "(rdfcompare)", "(rdfdiff)"] {
        assert!(out(&zsh).contains(alias), "{alias}");
    }
    // subcommands and their flags are completed
    assert!(out(&zsh).contains("--auth-config"));
    // `memory sync --no-ingest` exists only with the memory feature
    #[cfg(feature = "memory")]
    assert!(out(&zsh).contains("--no-ingest"));
    assert!(out(&zsh).contains("--layer"));
    for (shell, marker) in [
        ("bash", "complete -F _sparkles"),
        ("fish", "complete -c sparkles"),
        ("elvish", "edit:completion:arg-completer[sparkles]"),
        ("powershell", "Register-ArgumentCompleter"),
    ] {
        let o = run(&["completions", shell]);
        assert!(o.status.success(), "{shell}");
        assert!(out(&o).contains(marker), "{shell}");
    }
    let bad = run(&["completions", "nushell"]);
    assert_eq!(bad.status.code(), Some(2));
}

#[test]
fn man_pages() {
    let dir = tempfile::tempdir().unwrap();
    let man = dir.path().join("man");
    let o = run(&["man", "--dir", man.to_str().unwrap()]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let mut pages = vec![
        "sparkles.1",
        "sparkles-serve.1",
        "sparkles-tools-completions.1",
        "sparkles-config-edit.1",
        "sparkles-config-apply.1",
    ];
    // these commands exist only with their features
    if cfg!(feature = "shacl") {
        pages.push("sparkles-graph-validate-shacl.1");
    }
    if cfg!(feature = "reasoning") {
        pages.push("sparkles-graph-reason-run.1");
    }
    if cfg!(feature = "auth") {
        pages.push("sparkles-auth-login.1");
    }
    if cfg!(feature = "memory") {
        pages.extend([
            "sparkles-ai-memory-consolidate.1",
            "sparkles-ai-memory-maintenance.1",
        ]);
    }
    assert!(!man.join("sparkles-repo-list.1").exists());
    if cfg!(feature = "backup") {
        pages.push("sparkles-backup-repo-list.1");
    } else {
        assert!(!man.join("sparkles-backup-repo-list.1").exists());
    }
    for page in pages {
        let text = std::fs::read_to_string(man.join(page)).unwrap_or_else(|_| panic!("{page}"));
        assert!(text.contains(".TH"), "{page}");
    }
    assert!(!man.join("sparkles-help.1").exists());
    let serve = std::fs::read_to_string(man.join("sparkles-serve.1")).unwrap();
    let (_, memory) = serve.split_once(".SH \"MEMORY AND SPILL\"\n").unwrap();
    assert!(
        memory
            .split("\n.SH ")
            .next()
            .unwrap()
            .contains(r"\-\-spill\-dir")
    );
    let stdout = run(&["man"]);
    assert!(out(&stdout).contains(".SH SUBCOMMANDS"));
}

#[cfg(not(feature = "reasoning"))]
#[test]
fn infer_run_refuses_a_build_without_reasoning() {
    let legacy = run(&["infer", "--loc", "unused"]);
    let explicit = run(&["infer", "run", "--loc", "unused"]);
    assert_eq!(legacy.status.code(), Some(1));
    assert_eq!(explicit.status.code(), legacy.status.code());
    assert!(legacy.stdout.is_empty() && explicit.stdout.is_empty());
    for output in [legacy, explicit] {
        assert!(
            output
                .stderr
                .starts_with(b"Error: built without the `reasoning` feature\n"),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn openapi_document() {
    let o = run(&["openapi"]);
    assert!(o.status.success());
    let doc: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(doc["openapi"], "3.1.0");
    assert!(doc["paths"]["/api/v1/datasets"]["get"].is_object());
    assert!(
        doc["components"]["parameters"]["kind"]["schema"]["enum"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("index"))
    );
    assert!(
        doc["components"]["schemas"]["SettingsKind"]["properties"]["base"]["$ref"]
            == "#/components/schemas/IndexSettings"
    );
    for method in ["get", "put", "patch", "delete"] {
        let operation = &doc["paths"]["/api/v1/datasets/{ds}/settings/{kind}"][method];
        assert!(
            operation["parameters"]
                .as_array()
                .unwrap()
                .iter()
                .any(|param| param["name"] == "branch"
                    || param["$ref"] == "#/components/parameters/branch"),
            "{operation}"
        );
        if method != "get" {
            assert!(
                operation["description"]
                    .as_str()
                    .unwrap()
                    .contains("whole dataset")
            );
        }
    }
    let y = run(&["openapi", "--format", "yaml"]);
    assert!(out(&y).contains("\nopenapi: \"3.1.0\"\n"));
}

#[test]
fn help_and_unknown_option_exit_codes() {
    for flag in ["-h", "--help", "help"] {
        let output = run(&[flag]);
        assert_eq!(output.status.code(), Some(0), "{flag}");
        assert!(output.stderr.is_empty(), "{flag}");
        let help = out(&output);
        assert!(
            help.contains("sparkles load --create --loc ./db data.ttl"),
            "{help}"
        );
        assert!(help.contains("Server and SPARQL:"), "{help}");
        assert!(help.contains("Load and export data:"), "{help}");
        assert!(help.contains("Datasets and history:"), "{help}");
        assert!(
            help.contains("Use log for commits, diff for state differences"),
            "{help}"
        );
        assert!(help.contains("convert (riot)"), "{help}");
        assert!(help.contains("compare (rdfcompare, rdfdiff)"), "{help}");
        // the store and engine options are listed where a database is opened
        assert!(!help.contains("--cache-mb"), "{help}");
        assert!(help.contains("store and engine options"), "{help}");
        assert!(!help.contains("Other commands:"), "{help}");
        let (groups, _) = help.split_once("\nOptions:\n").unwrap();
        assert!(groups.lines().all(|line| line.len() <= 80), "{groups}");
    }
    assert_eq!(run(&["--item60-unknown-option"]).status.code(), Some(2));
    let serve = out(&run(&["serve", "--help"]));
    let (_, store) = serve
        .split_once("Store and engine options:\n")
        .expect(&serve);
    assert!(store.contains("--cache-mb"), "{serve}");
    assert!(!serve.contains("--wal-prealloc-kb"), "{serve}");
    assert!(!serve.contains("--outbound-block-private"), "{serve}");
    assert!(!serve.contains("--auto-compact-ratio"), "{serve}");
    assert!(serve.contains("--no-auto-compact"), "{serve}");
    for command in ["ping", "fmt", "openapi", "version"] {
        let help = run(&[command, "--help"]);
        if help.status.success() {
            let help = out(&help);
            assert!(!help.contains("--cache-mb"), "{command}: {help}");
            assert!(!help.contains("--algo-threads"), "{command}: {help}");
            assert!(!help.contains("--branch"), "{command}: {help}");
        }
    }
    // the flattened file tools and the nested repository commands, too
    let mut nested: Vec<&[&str]> = vec![&["convert"], &["compare"]];
    if cfg!(feature = "backup") {
        nested.extend([&["backup", "repo", "list"][..], &["repo", "list"]]);
    }
    for path in nested {
        let help = out(&run(&[path, &["--help"]].concat()));
        assert!(!help.contains("--cache-mb"), "{path:?}: {help}");
        assert!(
            !help.contains("Store and engine options"),
            "{path:?}: {help}"
        );
    }
    // `backup` itself opens a database, and lists them
    let backup = out(&run(&["backup", "--help"]));
    assert!(backup.contains("Store and engine options"), "{backup}");
    // a hidden flag still parses where it is ignored
    assert_eq!(run(&["openapi", "--cache-mb", "64"]).status.code(), Some(0));
    assert!(out(&run(&["query", "--help"])).contains("--outbound-block-private"));
}

#[test]
fn backup_repo_discovery() {
    let backup = run(&["backup", "--help"]);
    assert!(backup.status.success());
    let has_subcommand = |help: &str, name| {
        help.lines()
            .any(|line| line.split_whitespace().next() == Some(name))
    };
    let enabled = cfg!(feature = "backup");
    assert_eq!(has_subcommand(&out(&backup), "repo"), enabled);

    let (arg, code) = if enabled { ("--help", 0) } else { ("list", 2) };
    for prefix in [&["repo"][..], &["backup", "repo"]] {
        let output = run(&[prefix, &[arg]].concat());
        assert_eq!(output.status.code(), Some(code), "{prefix:?}");
        if enabled {
            let help = out(&output);
            for subcommand in ["list", "key", "verify"] {
                assert!(has_subcommand(&help, subcommand), "{prefix:?}");
            }
        } else {
            assert!(output.stdout.is_empty(), "{prefix:?}");
            assert!(String::from_utf8_lossy(&output.stderr).contains("repo"));
        }
    }

    let bash = run(&["completions", "bash"]);
    assert!(bash.status.success());
    assert_eq!(
        out(&bash).contains("sparkles__subcmd__backup,repo)"),
        enabled
    );
}

#[test]
fn serve_and_map_help() {
    let serve = run(&["serve", "--help"]);
    assert!(serve.status.success());
    let help = out(&serve);
    for (heading, option) in [
        ("Network and HTTP", "--port"),
        ("Datasets and storage", "--data"),
        ("Queries and request limits", "--timeout"),
        ("Memory and spill", "--spill-dir"),
        ("Advanced: request and response limits", "--max-rows"),
        (
            "Advanced: request and response limits",
            "--max-query-body-mb",
        ),
        (
            "Advanced: memory, spill, and disk budgets",
            "--query-spill-mb",
        ),
        ("Advanced: concurrency and background work", "--max-tasks"),
        ("Search, reasoning, and validation", "--query-reasoning"),
        ("Authentication and access", "--auth-config"),
        ("Logging, metrics, and tracing", "--no-access-log"),
        ("Optional services and models", "--models-dir"),
    ] {
        let (_, section) = help
            .split_once(&format!("{heading}:\n"))
            .unwrap_or_else(|| panic!("{heading}: {help}"));
        assert!(
            section
                .lines()
                .take_while(|line| line.is_empty() || line.starts_with(' '))
                .any(|line| line.split_whitespace().next() == Some(option)),
            "{heading}: {option}"
        );
    }

    assert_eq!(help.contains("--format-endpoint"), cfg!(feature = "fmt"));

    // the advanced headings come after the common ones, and before the store options
    let at = |heading: &str| {
        help.find(&format!("\n{heading}:\n"))
            .unwrap_or_else(|| panic!("{heading}: {help}"))
    };
    let advanced = at("Advanced: request and response limits");
    assert!(at("Network and HTTP") < advanced);
    assert!(at("Replication") < advanced);
    assert!(advanced < at("Advanced: memory, spill, and disk budgets"));
    assert!(
        at("Advanced: memory, spill, and disk budgets")
            < at("Advanced: concurrency and background work")
    );
    assert!(at("Advanced: concurrency and background work") < at("Store and engine options"));
    // `-h` leaves the advanced flags out and points to `--help`
    let short = run(&["serve", "-h"]);
    assert!(short.status.success());
    let short = out(&short);
    assert!(!short.contains("Advanced: "), "{short}");
    for flag in [
        "--max-rows ",
        "--max-query-body-mb",
        "--max-tasks",
        "--geo-mb",
    ] {
        assert!(!short.contains(flag), "{flag}: {short}");
    }
    for flag in [
        "--port",
        "--data",
        "--timeout",
        "--query-memory-mb",
        "--spill-dir",
    ] {
        assert!(short.contains(flag), "{flag}: {short}");
    }
    assert!(short.contains("see more with '--help'"), "{short}");

    for command in ["run", "get"] {
        let map = run(&["map", command, "--help"]);
        assert!(map.status.success());
        let help = out(&map);
        assert!(
            help.contains("Server URL for the stored mapping operation"),
            "{help}"
        );
        assert!(!help.contains("SPARKLES_SERVER"), "{help}");
    }
}

#[cfg(not(feature = "shacl"))]
#[test]
fn shacl_validate_refuses_a_build_without_shacl() {
    let legacy = run(&["shacl", "--shapes", "unused"]);
    let explicit = run(&["shacl", "validate", "--shapes", "unused"]);
    assert_eq!(legacy.status.code(), Some(1));
    assert_eq!(explicit.status.code(), legacy.status.code());
    assert!(legacy.stdout.is_empty() && explicit.stdout.is_empty());
    for output in [legacy, explicit] {
        assert!(
            output
                .stderr
                .starts_with(b"Error: built without the `shacl` feature\n"),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn version_output_and_exit_status() {
    let success = |args: &[&str]| {
        let output = run(args);
        assert_eq!(output.status.code(), Some(0), "{args:?}: {output:?}");
        assert!(output.stderr.is_empty(), "{args:?}: {output:?}");
        out(&output)
    };
    let concise = format!("sparkles {}\n", env!("CARGO_PKG_VERSION"));
    for args in [["--version"], ["-V"], ["version"]] {
        assert_eq!(success(&args), concise);
    }
    let verbose = success(&["version", "--verbose"]);
    assert_eq!(verbose, success(&["--version", "--verbose"]));
    assert_eq!(verbose, success(&["-V", "--verbose"]));
    assert_eq!(
        verbose,
        success(&["--log-format", "json", "--version", "--verbose"])
    );
    assert!(verbose.starts_with(&concise));
    let json = success(&["version", "--format", "json"]);
    assert_eq!(
        json,
        success(&["--version", "--verbose", "--format", "json"])
    );
    for version in ["--version", "-V"] {
        assert_eq!(json, success(&[version, "--format", "json"]));
        let bad = run(&[version, "--format", "invalid"]);
        assert_eq!(bad.status.code(), Some(2));
        assert!(bad.stdout.is_empty() && !bad.stderr.is_empty());
    }
    let info: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(info["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(info["target"], env!("SPARKLES_TARGET"));
    assert!(
        info["target"]
            .as_str()
            .is_some_and(|target| !target.is_empty())
    );
    assert_eq!(info["commit"], env!("SPARKLES_BUILD_COMMIT"));
    assert_eq!(info["formats"], sparkles::formats::report());
    let allocator = if cfg!(feature = "mimalloc") {
        "mimalloc"
    } else {
        "system"
    };
    assert_eq!(info["allocator"], allocator);
    for field in ["commit", "target", "profile", "allocator"] {
        assert!(verbose.contains(&format!("{field}: {}\n", info[field].as_str().unwrap())));
    }
    let features = info["features"].as_array().unwrap();
    for (feature, enabled) in [
        ("default", cfg!(feature = "default")),
        ("mimalloc", cfg!(feature = "mimalloc")),
        ("backup-encryption", cfg!(feature = "backup-encryption")),
    ] {
        assert_eq!(features.iter().any(|v| v == feature), enabled);
    }
    assert!(verbose.contains("features: "));
    for kind in sparkles::formats::KINDS {
        assert!(verbose.contains(&format!(
            "  {}: reads {}, writes {}\n",
            kind.id,
            kind.readable(),
            kind.writes
        )));
    }
    assert!(verbose.contains("settings:\n"));
    let bad = run(&["version", "--format", "unknown"]);
    assert_eq!(bad.status.code(), Some(2));
    assert!(bad.stdout.is_empty() && !bad.stderr.is_empty());
}

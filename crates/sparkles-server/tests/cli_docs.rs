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
fn discovery_and_executable_help_agree() {
    let paths = run(&["help", "--all"]);
    assert!(paths.status.success());
    let text = out(&paths);
    let leaves = text.lines().collect::<std::collections::BTreeSet<_>>();
    assert_eq!(leaves.len(), text.lines().count());
    let discovery = run(&["help", "--all", "--format=json"]);
    assert!(discovery.status.success());
    let doc: serde_json::Value = serde_json::from_slice(&discovery.stdout).unwrap();
    let mut commands = std::collections::BTreeSet::new();
    for item in doc["commands"].as_array().unwrap() {
        let path = item["path"]
            .as_array()
            .unwrap()
            .iter()
            .map(|word| word.as_str().unwrap())
            .collect::<Vec<_>>()
            .join(" ");
        assert!(commands.insert(path));
        assert_eq!(item["aliases"], serde_json::json!([]));
    }
    let discovered = commands
        .iter()
        .filter(|p| !commands.iter().any(|q| q.starts_with(&format!("{p} "))))
        .map(String::as_str)
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(leaves, discovered);
    for args in [
        &["ping"][..],
        &["query", "--loc", "db", "ASK{}"],
        &["serve", "--store", "db"],
    ] {
        assert_eq!(run(args).status.code(), Some(2), "{args:?}");
    }
}

#[test]
fn completions_for_each_shell() {
    let zsh = run(&["tools", "completions", "zsh"]);
    assert!(zsh.status.success());
    assert!(out(&zsh).starts_with("#compdef sparkles"));
    for alias in ["(riot)", "(rdfcompare)", "(rdfdiff)"] {
        assert!(!out(&zsh).contains(alias), "{alias}");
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
        let o = run(&["tools", "completions", shell]);
        assert!(o.status.success(), "{shell}");
        assert!(out(&o).contains(marker), "{shell}");
    }
    let bad = run(&["tools", "completions", "nushell"]);
    assert_eq!(bad.status.code(), Some(2));
}

#[test]
fn man_pages() {
    let dir = tempfile::tempdir().unwrap();
    let man = dir.path().join("man");
    let o = run(&["tools", "man", "--dir", man.to_str().unwrap()]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let mut pages = vec![
        "sparkles.1",
        "sparkles-serve.1",
        "sparkles-catalog.1",
        "sparkles-catalog-list.1",
        "sparkles-catalog-search.1",
        "sparkles-catalog-sources.1",
        "sparkles-catalog-harvest.1",
        "sparkles-catalog-fetch.1",
        "sparkles-catalog-install.1",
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
    let stdout = run(&["tools", "man"]);
    assert!(out(&stdout).contains(".SH SUBCOMMANDS"));
}

#[cfg(not(feature = "reasoning"))]
#[test]
fn infer_run_refuses_a_build_without_reasoning() {
    let legacy = run(&["graph", "reason", "run", "--store", "unused"]);
    let explicit = run(&["graph", "reason", "run", "--store", "unused"]);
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
    let o = run(&["tools", "openapi"]);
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
    let y = run(&["tools", "openapi", "--format", "yaml"]);
    assert!(out(&y).contains("\nopenapi: \"3.1.0\"\n"));
}

#[test]
fn help_and_unknown_option_exit_codes() {
    for flag in ["-h", "--help", "help"] {
        let output = run(&[flag]);
        assert_eq!(output.status.code(), Some(0), "{flag}");
        assert!(output.stderr.is_empty(), "{flag}");
        let help = out(&output);
        assert!(help.contains("sparkles help --search TERM"), "{help}");
        assert!(!help.contains("--cache-mb"), "{help}");
        for name in ["query", "serve", "tools", "graph", "dataset", "config"] {
            assert!(
                help.lines()
                    .any(|l| l.split_whitespace().next() == Some(name)),
                "{help}"
            );
        }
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
    let mut nested: Vec<&[&str]> = vec![
        &["tools", "convert"],
        &["tools", "compare"],
        &["tools", "openapi"],
        &["tools", "version"],
    ];
    if cfg!(feature = "auth") {
        nested.push(&["server", "ready"]);
    }
    if cfg!(feature = "backup") {
        nested.push(&["backup", "repo", "list"]);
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
    // An engine flag is rejected where the command cannot use it.
    assert_eq!(
        run(&["tools", "openapi", "--cache-mb", "64"]).status.code(),
        Some(2)
    );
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
    assert_eq!(run(&["repo", "--help"]).status.code(), Some(2));
    {
        let prefix = &["backup", "repo"][..];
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

    let bash = run(&["tools", "completions", "bash"]);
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
        ("Datasets and storage", "--data-dir"),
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
        "--data-dir",
        "--timeout",
        "--query-memory-mb",
        "--spill-dir",
    ] {
        assert!(short.contains(flag), "{flag}: {short}");
    }
    assert!(short.contains("see more with '--help'"), "{short}");

    for command in ["apply", "get"] {
        let map = run(&["graph", "mapping", command, "--help"]);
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
    let legacy = run(&["graph", "validate", "shacl", "--shapes", "unused"]);
    let explicit = run(&["graph", "validate", "shacl", "--shapes", "unused"]);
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
    for args in [&["--version"][..], &["-V"], &["tools", "version"]] {
        assert_eq!(success(args), concise);
    }
    let verbose = success(&["tools", "version", "--verbose"]);
    assert_eq!(verbose, success(&["--version", "--verbose"]));
    assert_eq!(verbose, success(&["-V", "--verbose"]));
    assert_eq!(
        verbose,
        success(&["--log-format", "json", "--version", "--verbose"])
    );
    assert!(verbose.starts_with(&concise));
    let json = success(&["tools", "version", "--format", "json"]);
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
    let bad = run(&["tools", "version", "--format", "unknown"]);
    assert_eq!(bad.status.code(), Some(2));
    assert!(bad.stdout.is_empty() && !bad.stderr.is_empty());
}

//! Compose the installed tree from the feature-filtered typed command definitions.
//! A route is absent when its handler was omitted at compile time.
use super::{Cli, routes::ROUTES};
use clap::{Arg, ArgAction, Command, CommandFactory};
use std::collections::BTreeMap;

type Route = (&'static str, &'static str, bool);

#[derive(Default)]
struct Node {
    children: BTreeMap<&'static str, Node>,
    leaf: Option<Command>,
}

fn about(name: &'static str) -> &'static str {
    match name {
        "catalog" => "Search registries and install versioned resources",
        "branch" => "Manage branches, merges, snapshots and Git exchange",
        "dataset" => "Create, clone, archive and maintain datasets",
        "index" => "Manage text, spatial and vector indexes",
        "instance" => "Manage named catalogs and remote deployments",
        "config" => "Inspect and edit server and dataset settings",
        "server" => "Check health, queries, tasks, replication and secrets",
        "auth" => "Sign in and manage access",
        "backup" => "Manage repositories, backups and restores",
        "graph" => "Explore, validate and reason over graphs",
        "robot" => "Run ROBOT 1.9.11-compatible OWL ontology pipelines",
        "ai" => "Ask questions, ingest documents, and use memory and MCP",
        "tools" => "Convert, check and format files or generate reference documentation",
        _ => name,
    }
}

impl Node {
    fn build(self, name: &'static str) -> Command {
        if let Some(cmd) = self.leaf {
            return cmd.name(name).alias(None);
        }
        Command::new(name)
            .about(about(name))
            .subcommand_required(true)
            .arg_required_else_help(true)
            .subcommands(
                self.children
                    .into_iter()
                    .map(|(name, node)| node.build(name)),
            )
    }
}

fn flag(name: &'static str, help: &'static str) -> Arg {
    Arg::new(name)
        .long(name)
        .action(ArgAction::SetTrue)
        .help(help)
}

fn leaf(source: &Command, (path, handler, experimental): Route) -> Option<Command> {
    let mut cmd = source;
    let mut inherited = Vec::new();
    for word in handler.split_whitespace() {
        if !std::ptr::eq(source, cmd) {
            inherited.extend(
                cmd.get_arguments()
                    .filter(|a| {
                        a.is_global_set() || matches!(cmd.get_name(), "graphql" | "graphrag")
                    })
                    .cloned(),
            );
        }
        cmd = cmd.find_subcommand(word)?;
    }
    if !super::discovery::available(&handler.split_whitespace().collect::<Vec<_>>()) {
        return None;
    }
    let mut cmd = cmd.clone().args(inherited);
    if experimental {
        cmd = cmd.after_help("The remote operation is experimental.");
    }
    let has = |name: &str| cmd.get_arguments().any(|a| a.get_long() == Some(name));
    let has_format = has("format");
    let has_output = has("output");
    let has_input = has("input");
    // Some typed handlers already open an entire catalog. Preserve their
    // dataset selections, including repeated names and whole-server backups.
    let catalog_data = has("data")
        && (matches!(
            path,
            "serve" | "config check" | "dataset migrate" | "dataset verify"
        ) || path.starts_with("backup ")
            || path.starts_with("ai models ")
            || path.starts_with("server secrets ")
            || path.starts_with("index text dict "));
    let has_data_dir = has("data-dir") || catalog_data;
    let has_json = has("json");
    let has_yes = has("yes");
    let has_preview = has("dry-run");
    let has_results = has("results");
    let has_store = has("loc");
    let has_dataset = has("dataset");
    let serve = matches!(path, "serve" | "config check");
    cmd = cmd.mut_args(|arg| match arg.get_long() {
        None if handler.starts_with("source ") && arg.get_id() == "dataset" => arg.long("dataset"),
        None if handler.starts_with("settings ") && arg.get_id() == "dataset" => arg
            .long("dataset")
            .required(false)
            .help("Dataset name on the server"),
        Some("global") if handler.starts_with("settings ") => arg
            .long("scope")
            .action(ArgAction::Set)
            .value_parser(["server"])
            .help("Select server-wide settings"),
        Some("json") if matches!(handler, "queries put" | "algo projections put") => {
            arg.long("definition").value_name("FILE")
        }
        None if matches!(path, "dataset create" | "dataset delete" | "dataset rename") => {
            arg.required(false)
        }
        None if path == "diff" && arg.get_id() == "from" => arg.long("from"),
        None if path == "diff" && arg.get_id() == "to" => arg.long("to"),
        None if path == "dataset clone" && arg.get_id() == "source" => arg.long("dataset"),
        None if path == "dataset clone" && arg.get_id() == "name" => arg.long("to"),
        None if path == "config import fuseki" && arg.get_id() == "source" => arg
            .long("source")
            .hide(true)
            .required(false)
            .default_value("fuseki"),
        Some("loc") => arg.long(if serve { "mount" } else { "store" }),
        Some("data") if catalog_data => arg.long("data-dir"),
        Some("data") if !has_input => arg.long("input"),
        Some("results") if !has_format => arg.long("format"),
        Some("out") if !has_output => arg.long("output"),
        Some("format") if matches!(path, "load" | "patch") => arg.long("input-format"),
        Some("json") if !path.starts_with("catalog ") => arg.hide(true),
        Some("path") if handler == "ping" => arg.hide(true),
        Some("from-archive") if path == "dataset archive import" => arg.long("input"),
        Some("query" | "update") if matches!(path, "query" | "update") => {
            arg.visible_alias(None).long("file")
        }
        _ => arg,
    });
    if has_json && !has_format && !has_results || matches!(path, "load" | "patch") {
        cmd = cmd.arg(
            Arg::new("report-format")
                .long("format")
                .value_parser(["json"]),
        );
    }
    let mutation = super::routes::MUTATIONS.contains(&path);
    if mutation && !has_yes {
        cmd = cmd.arg(flag(
            "yes",
            "Confirm a destructive action without prompting",
        ));
    }
    if mutation && !has_preview {
        cmd = cmd.arg(flag(
            "dry-run",
            "Request a preview. Unsupported previews fail before execution",
        ));
    }
    if has_store && !serve && !has_data_dir && has_dataset {
        cmd = cmd.arg(
            Arg::new("catalog-dir")
                .long("data-dir")
                .value_name("DIR")
                .help("Stopped catalog containing --dataset"),
        );
    }
    if matches!(
        path,
        "graph reason explain"
            | "graph reason clear"
            | "graph reason status"
            | "graph reason diagnostics"
            | "graph reason diff"
    ) {
        cmd = cmd
            .mut_arg("loc", |a| a.required(false))
            .arg(Arg::new("server").long("server").value_name("URL"))
            .arg(Arg::new("dataset").long("dataset").value_name("NAME"))
            .arg(flag("insecure-http", "Allow plain HTTP to a remote server"));
    }
    if super::native::supports(path) || path == "ai mcp" {
        cmd = cmd.mut_args(|a| {
            if matches!(a.get_id().as_str(), "loc" | "data") {
                a.required(false)
            } else {
                a
            }
        });
        for name in ["server", "dataset", "insecure-http", "format"] {
            if name == "format" && path == "ai mcp"
                || name == "dataset" && path.starts_with("backup ")
                || cmd.get_arguments().any(|a| a.get_long() == Some(name))
            {
                continue;
            }
            let arg = match name {
                "server" => Arg::new("remote-server").long(name).value_name("URL"),
                "dataset" => Arg::new("remote-dataset").long(name).value_name("NAME"),
                "format" => Arg::new("remote-format")
                    .long(name)
                    .value_parser(["json"])
                    .help("Remote JSON response"),
                _ => flag("insecure-http", "Allow plain HTTP to a remote server"),
            };
            cmd = cmd.arg(arg);
        }
    }
    if matches!(
        path,
        "graph reason run"
            | "graph reason classify"
            | "graph reason dl-query"
            | "graph ontology check"
            | "graph ontology parse"
            | "graph ontology module"
            | "graph ontology guards"
            | "tools compare"
            | "tools convert"
            | "tools map draft"
    ) && !has_input
    {
        cmd = cmd.arg(
            Arg::new("input-path")
                .long("input")
                .value_name("FILE")
                .action(ArgAction::Append),
        );
    }
    let options: &[(&str, &str, &str)] = match path {
        "config show" => &[
            ("store", "DIR", "Read local settings"),
            ("config", "FILE", "Configuration file for --effective"),
            ("data-dir", "DIR", "Catalog for --effective"),
            ("mount", "NAME=PATH", "Database for --effective"),
        ],
        "config diff" => &[
            ("store", "DIR", "Read local settings"),
            ("data-dir", "DIR", "Stopped catalog containing --dataset"),
        ],
        "config edit" => &[(
            "store",
            "DIR",
            "Edit local compaction, describe or quota settings",
        )],
        "config set" | "config reset" => &[("store", "DIR", "Change local settings")],
        "dataset archive import" => &[(
            "file",
            "FILE|-",
            "Archive to upload to --server as --to NAME",
        )],
        "dataset clone" => &[("store", "DIR", "Clone a local database to --to DIR")],
        "dump" => &[(
            "output-dir",
            "DIR",
            "Write an N-Quads backup in this directory",
        )],
        "backup protected check" | "backup protected restore" => {
            &[("name", "NAME", "Remote backup name")]
        }
        "dataset create" | "dataset delete" => &[("dataset", "NAME", "Dataset name")],
        "dataset rename" => &[
            ("dataset", "NAME", "Dataset name"),
            ("to", "NAME", "New dataset name"),
        ],
        "graph validate shacl" | "graph validate shex" => {
            &[("file", "FILE", "Schema file for --parse-only")]
        }
        "server secrets rekey" => &[("output", "FILE", "Destination for --recovery-kit")],
        _ => &[],
    };
    for &(name, value, help) in options {
        if !cmd
            .get_arguments()
            .any(|a| a.get_long() == Some(name) || a.get_id() == name)
        {
            cmd = cmd.arg(Arg::new(name).long(name).value_name(value).help(help));
        }
    }
    match path {
        "tools convert" => {
            cmd = cmd.group(
                clap::ArgGroup::new("template_input")
                    .multiple(true)
                    .args(["template", "mapping"]),
            );
            let csv = source.find_subcommand("csv")?.find_subcommand("convert")?;
            for arg in csv
                .get_arguments()
                .filter(|a| a.get_long().is_some() && a.get_long() != Some("format"))
            {
                if !cmd
                    .get_arguments()
                    .any(|a| a.get_id() == arg.get_id() || a.get_long() == arg.get_long())
                {
                    cmd = cmd.arg(arg.clone());
                }
            }
        }
        "server secrets rekey" => cmd = cmd.arg(flag("recovery-kit", "Write a recovery kit")),
        "query" | "update" => {
            cmd = cmd.arg(
                Arg::new("endpoint")
                    .long("endpoint")
                    .value_name("URL")
                    .help("Exact external SPARQL endpoint. No saved credentials are sent"),
            )
        }
        "log" => {
            cmd = cmd.arg(flag("changes", "Show recorded changes instead of commits"));
            let history = source.find_subcommand("history")?;
            for arg in history.get_arguments() {
                if !cmd.get_arguments().any(|a| a.get_id() == arg.get_id()) {
                    cmd = cmd.arg(arg.clone().requires("changes"));
                }
            }
        }
        "config show" => {
            cmd = cmd.arg(flag(
                "effective",
                "Show resolved configuration and field provenance",
            ))
        }
        "graph validate shacl" | "graph validate shex" => {
            let schema = if path.ends_with("shacl") {
                "shapes"
            } else {
                cmd = cmd.mut_group("selection", |g| g.arg("parse-only"));
                "schema"
            };
            cmd = cmd
                .arg(
                    flag("parse-only", "Parse schemas without opening a dataset")
                        .requires("file")
                        .conflicts_with(schema),
                )
                .mut_arg("file", |a| a.requires("parse-only"))
                .mut_group("source", |g| g.arg("parse-only"))
                .mut_arg(schema, |a| {
                    a.required(false).required_unless_present("parse-only")
                })
        }
        "auth token create" => cmd = cmd.arg(flag("offline", "Generate a static token offline")),
        "server live" => cmd = cmd.about("Check server liveness"),
        _ => {}
    }
    // Include variant-specific flags before validating the public spelling.
    // The selected handler enforces its own required arguments and conflicts.
    let variants: &[&str] = match path {
        "query" => &["rsparql"],
        "update" => &["rupdate"],
        "dump" => &["backup"],
        "config set" => &["settings validation set", "compaction", "quota", "infer"],
        "config check" => &["settings check"],
        "config show" => &["config show"],
        "auth token create" => &["auth gen-token"],
        "graph validate shacl" => &["shacl parse"],
        "graph validate shex" => &["shex parse"],
        "dataset clone" => &["clone"],
        "server secrets rekey" => &["secrets recovery-kit"],
        _ => &[],
    };
    for variant in variants {
        let Some(other) = variant
            .split_whitespace()
            .try_fold(source, |c, w| c.find_subcommand(w))
        else {
            continue;
        };
        for arg in other.get_arguments() {
            let Some(long) = arg.get_long() else {
                continue;
            };
            if arg.is_hide_set()
                || (*variant == "infer"
                    && !matches!(
                        long,
                        "rules"
                            | "profile"
                            | "imports"
                            | "data-graph"
                            | "ontology-graph"
                            | "vocab"
                            | "location-mapping"
                            | "geo-default-geometry"
                    ))
                || matches!(
                    long,
                    "json"
                        | "results"
                        | "loc"
                        | "data"
                        | "default"
                        | "from-archive"
                        | "service"
                        | "query"
                        | "update"
                )
                || cmd.get_arguments().any(|a| {
                    a.get_id() == arg.get_id()
                        || a.get_long() == Some(long)
                        || a.get_short().is_some() && a.get_short() == arg.get_short()
                })
            {
                continue;
            }
            use clap::builder::Resettable::Reset;
            let mut arg = arg
                .clone()
                .required(false)
                .requires(Reset)
                .conflicts_with(Reset)
                .group(Reset);
            if long == "out" {
                if cmd.get_arguments().any(|a| a.get_long() == Some("output")) {
                    continue;
                }
                arg = arg.long("output");
            }
            cmd = cmd.arg(arg);
        }
    }
    if path == "config set" {
        cmd = cmd.arg(
            Arg::new("query-default")
                .long("query-default")
                .value_name("MODE"),
        );
    }
    if !serve
        && !path.starts_with("instance ")
        && cmd
            .get_arguments()
            .any(|a| matches!(a.get_long(), Some("server" | "data-dir")))
    {
        if !cmd.get_arguments().any(|a| a.get_long() == Some("profile")) {
            cmd = cmd.arg(profile());
        }
        if !cmd.get_arguments().any(|a| a.get_long() == Some("config")) {
            cmd = cmd.arg(config());
        }
        cmd = cmd.mut_args(|arg| {
            if arg.get_long() == Some("server") {
                arg.value_name("URL|@NAME")
            } else {
                arg
            }
        });
    }
    Some(cmd)
}

fn profile() -> Arg {
    Arg::new("instance-profile").long("profile").value_name("NAME")
        .help("Select a named instance. Put this before the command when --profile selects a reasoning profile")
}

fn config() -> Arg {
    Arg::new("instance-config")
        .long("config")
        .value_name("PATH")
        .action(ArgAction::Append)
        .help("Read a version 1 configuration root. Repeat to compose roots")
}

pub(super) fn command(man: bool) -> Command {
    let source = Cli::command();
    let mut tree = Node::default();
    for &route in ROUTES {
        if let Some(cmd) = leaf(&source, route) {
            let mut node = &mut tree;
            for word in route.0.split_whitespace() {
                node = node.children.entry(word).or_default();
            }
            node.leaf = Some(cmd);
        }
    }
    let root = Command::new("sparkles")
        .version(env!("CARGO_PKG_VERSION"))
        .about("RDF databases and SPARQL")
        .subcommand_required(true)
        .arg_required_else_help(true)
        .disable_help_subcommand(man)
        .args(source.get_arguments().cloned())
        .arg(profile())
        .arg(config())
        .after_help(
            "Use sparkles help COMMAND, sparkles help --all or sparkles help --search TERM.",
        );
    let mut cmd = root.subcommands(
        tree.children
            .into_iter()
            .map(|(name, node)| node.build(name)),
    );
    cmd.build();
    cmd.mut_args(|a| {
        if super::STORE_FLAGS.contains(&a.get_id().as_str())
            || super::is_tls_flag(a.get_id().as_str())
            || a.get_id() == "branch"
        {
            a.hide(true)
        } else {
            a
        }
    })
    .mut_subcommands(|c| super::scope_global_args(c, &[]))
}

/// Hidden implementation selectors are kept for clap dependency resolution.
/// They are unavailable both to the dispatcher and to compatibility capture.
pub(crate) fn accepts(command: &Command, arg: &Arg) -> bool {
    !arg.is_hide_set()
        || !(arg.is_global_set()
            || matches!(
                arg.get_long(),
                Some("json" | "path" | "source" | "bridge-dataset")
            )
            || command.get_groups().any(|group| {
                group.get_id() == "unsupported" && group.get_args().any(|id| id == arg.get_id())
            }))
}

pub(super) fn search(term: &str) -> impl Iterator<Item = String> {
    let term = term.to_lowercase();
    super::routes::HINTS
        .iter()
        .filter(move |(old, hint)| old.contains(&term) || hint.to_lowercase().contains(&term))
        .map(|(old, hint)| format!("{old}    {hint}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn frozen_paths() {
        std::thread::Builder::new()
            .stack_size(crate::THREAD_STACK)
            .spawn(|| {
                let cmd = command(false);
                let paths: Vec<_> = ROUTES
                    .iter()
                    .filter(|(p, _, _)| {
                        p.split_whitespace()
                            .try_fold(&cmd, |c, w| c.find_subcommand(w))
                            .is_none()
                    })
                    .collect();
                #[cfg(feature = "default")]
                assert!(paths.is_empty(), "{paths:?}");
                #[cfg(feature = "default")]
                {
                    fn leaves(cmd: &Command) -> usize {
                        let mut children = cmd
                            .get_subcommands()
                            .filter(|c| c.get_name() != "help")
                            .peekable();
                        if children.peek().is_none() {
                            1
                        } else {
                            children.map(leaves).sum()
                        }
                    }
                    assert_eq!(
                        cmd.get_subcommands()
                            .filter(|c| c.get_name() != "help")
                            .count(),
                        22
                    );
                    assert_eq!(leaves(&cmd), 285);
                    // a handler without a route cannot be reached
                    let handlers = Cli::command();
                    for handler in handlers
                        .find_subcommand("source")
                        .unwrap()
                        .get_subcommands()
                        .filter(|c| c.get_name() != "help")
                    {
                        let handler = format!("source {}", handler.get_name());
                        assert!(
                            ROUTES.iter().any(|(_, name, _)| *name == handler),
                            "{handler}"
                        );
                    }
                    for path in super::super::routes::REMOTE_DATASET {
                        let leaf = path
                            .split_whitespace()
                            .try_fold(&cmd, |c, word| c.find_subcommand(word))
                            .unwrap();
                        for flag in ["server", "dataset"] {
                            assert!(
                                leaf.get_arguments()
                                    .any(|a| !a.is_hide_set() && a.get_long() == Some(flag)),
                                "{path} --{flag}"
                            );
                        }
                    }
                }
                let _ = paths;
                assert_eq!(
                    search("riot").next().unwrap(),
                    "riot    Use sparkles tools convert."
                );
                assert!(cmd.find_subcommand("riot").is_none());
            })
            .unwrap()
            .join()
            .unwrap();
    }
}

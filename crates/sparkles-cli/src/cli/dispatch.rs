//! Resolve the public route before asking its typed handler to validate the operands.
//! No request is opened during routing or command discovery.
use super::{Cli, report, routes::ROUTES, surface};
use anyhow::{Context, Result, ensure};
use clap::{ArgMatches, Command, CommandFactory, error::ErrorKind};
use std::{
    ffi::{OsStr, OsString},
    io::{IsTerminal, Write},
    path::PathBuf,
};

pub(super) type Args = Vec<OsString>;

pub(super) fn option(args: &[OsString], flag: &str) -> Option<usize> {
    args.iter()
        .take_while(|word| *word != "--")
        .position(|word| word == flag)
}

pub(super) fn take(args: &mut Args, flag: &str) -> Result<Option<OsString>> {
    let Some(i) = option(args, flag) else {
        return Ok(None);
    };
    ensure!(
        args.get(i + 1)
            .is_some_and(|v| !v.as_encoded_bytes().starts_with(b"--")),
        "missing value after {flag}"
    );
    args.remove(i);
    let value = args.remove(i);
    ensure!(option(args, flag).is_none(), "duplicate option {flag}");
    Ok(Some(value))
}

pub(super) fn switch(args: &mut Args, flag: &str) -> bool {
    if let Some(i) = option(args, flag) {
        args.remove(i);
        true
    } else {
        false
    }
}

fn clap_error(
    cmd: &Command,
    color: clap::ColorChoice,
    kind: ErrorKind,
    message: impl std::fmt::Display,
) -> clap::Error {
    super::style::apply_clap_color(cmd.clone(), color).error(kind, message)
}

pub(super) fn conflict(cmd: &Command, message: &str) -> anyhow::Error {
    clap_error(cmd, cmd.get_color(), ErrorKind::ArgumentConflict, message).into()
}

struct CatalogTarget {
    dir: PathBuf,
    name: String,
    acquire: bool,
}

// Skip option values when deciding whether an ontology file was supplied
// positionally or a later step of a chain has begun.
pub(super) fn positional_indices<'a>(
    cmd: &'a Command,
    args: &'a [OsString],
) -> impl Iterator<Item = usize> + 'a {
    let mut skip = false;
    args.iter().enumerate().filter_map(move |(index, value)| {
        if std::mem::take(&mut skip) {
            return None;
        }
        let Some(text) = value.to_str() else {
            return Some(index);
        };
        if !text.starts_with('-') || text == "-" {
            return Some(index);
        }
        skip = cmd.get_arguments().any(|arg| {
            arg.get_action().takes_values()
                && (arg
                    .get_long()
                    .is_some_and(|name| text.strip_prefix("--") == Some(name))
                    || arg.get_short().is_some_and(|short| {
                        text.strip_prefix('-') == Some(short.encode_utf8(&mut [0; 4]))
                    }))
        });
        None
    })
}

pub(super) fn file_target(cmd: &Command, path: &str, args: &[OsString]) -> bool {
    (path.starts_with("graph ontology ")
        || matches!(
            path,
            "graph reason run" | "graph reason classify" | "graph reason dl-query"
        ))
        && (option(args, "--file").is_some()
            || matches!(
                path,
                "graph ontology check" | "graph reason run" | "graph reason classify"
            ) && positional_indices(cmd, args).next().is_some())
}

fn forwards_server(path: &str) -> bool {
    path.starts_with("graph validate ")
        || path.starts_with("graph reason ")
        || path.starts_with("graph ontology ")
}

/// A dataset option alone says nothing about how the handler selects a server.
/// Some handlers read the environment themselves, others rely on resolve().
pub(super) fn accepts_ambient_server(cmd: &Command, path: &str) -> bool {
    cmd.get_arguments().any(|a| {
        a.get_long() == Some("server") && a.get_env() == Some(OsStr::new("SPARKLES_SERVER"))
    }) || matches!(path, "query" | "update" | "log" | "diff")
        || (super::routes::REMOTE_DATASET.contains(&path)
            && (forwards_server(path) || super::native::supports(path) || path == "ai mcp"))
}

fn resolve(
    cmd: &Command,
    path: &str,
    catalog_target: bool,
    handler: &mut &'static str,
    args: &mut Args,
) -> Result<Option<CatalogTarget>> {
    let mut catalog = None;
    let has = |k| option(args, k).is_some();
    let endpoint = has("--endpoint");
    let store = has("--store");
    let input = has("--input");
    let dir = has("--data-dir");
    let offline = has("--offline");
    let local = store || dir || input || offline || endpoint;
    if (super::native::supports(path) || path.starts_with("graph reason "))
        && local
        && (has("--server") || has("--dataset") && !dir)
    {
        return Err(clap_error(
            cmd,
            cmd.get_color(),
            ErrorKind::ArgumentConflict,
            "--store or --input conflicts with --server and --dataset",
        )
        .into());
    }
    let everyday = matches!(
        path,
        "load" | "query" | "update" | "patch" | "dump" | "log" | "diff"
    );
    if path == "serve" && store {
        return Err(clap_error(
            cmd,
            cmd.get_color(),
            ErrorKind::UnknownArgument,
            "serve uses --mount NAME=PATH",
        )
        .into());
    }
    if path == "graph reason run" && store && has("--server") {
        return Err(clap_error(
            cmd,
            cmd.get_color(),
            ErrorKind::ArgumentConflict,
            "--store conflicts with --server",
        )
        .into());
    }
    if everyday
        && ([store, dir, input, endpoint, has("--server")]
            .into_iter()
            .filter(|b| *b)
            .count()
            > 1
            || has("--dataset") && (store || input || endpoint))
    {
        return Err(super::target::usage(
            path,
            ErrorKind::ArgumentConflict,
            &format!(
                "choose one {path} target: --store PATH, --input FILE, --data-dir DIR --dataset NAME, --endpoint URL or --server URL --dataset NAME"
            ),
        ));
    }
    if dir && (everyday || catalog_target || path == "config diff") {
        ensure!(
            !store && !has("--server"),
            "--data-dir conflicts with --store and --server"
        );
        let dir = PathBuf::from(take(args, "--data-dir")?.unwrap());
        let name = take(args, "--dataset")?.context("--data-dir needs --dataset NAME")?;
        catalog = Some(CatalogTarget {
            dir,
            name: name
                .into_string()
                .map_err(|_| anyhow::anyhow!("invalid --dataset"))?,
            acquire: path != "log" && option(args, "--dry-run").is_none(),
        });
        // Validate the complete typed invocation with a placeholder. Recover the
        // catalog and look up its current path only after validation succeeds.
        args.extend(["--store".into(), ".".into()]);
    }
    let file_mode = file_target(cmd, path, args);
    // An explicit MCP bridge URL already selects the target. Do not translate
    // the ambient server or its dataset into a second set of bridge arguments.
    let bridge_url = path == "ai mcp" && option(args, "--url").is_some();
    let remote = !local
        && !bridge_url
        && !file_mode
        && option(args, "--parse-only").is_none()
        && option(args, "--effective").is_none()
        && option(args, "--scope").is_none()
        && super::routes::REMOTE_DATASET.contains(&path)
        && (option(args, "--server").is_some()
            || accepts_ambient_server(cmd, path) && std::env::var_os("SPARKLES_SERVER").is_some());
    if remote
        && option(args, "--dataset").is_none()
        && let Some(dataset) = std::env::var_os("SPARKLES_DATASET")
    {
        args.extend(["--dataset".into(), dataset]);
    }
    if remote
        && forwards_server(path)
        && option(args, "--server").is_none()
        && let Some(server) = std::env::var_os("SPARKLES_SERVER")
    {
        args.extend(["--server".into(), server]);
    }
    if super::native::supports(path) && (option(args, "--server").is_some() || remote) {
        if option(args, "--server").is_none()
            && let Some(server) = std::env::var_os("SPARKLES_SERVER")
        {
            args.extend(["--server".into(), server]);
        }
        *handler = "native";
        return Ok(catalog);
    }
    if endpoint {
        ensure!(
            matches!(path, "query" | "update"),
            "--endpoint only supports query and update"
        );
        *handler = if path == "query" {
            "rsparql"
        } else {
            "rupdate"
        };
    }
    if matches!(path, "tools compare" | "tools convert") && input {
        while let Some(i) = option(args, "--input") {
            ensure!(
                args.get(i + 1)
                    .is_some_and(|v| !v.as_encoded_bytes().starts_with(b"--")),
                "missing value after --input"
            );
            args.remove(i);
        }
    }
    match path {
        "ai mcp" if remote => {
            let url = take(args, "--server")?
                .or_else(|| std::env::var_os("SPARKLES_SERVER"))
                .context("missing --server")?;
            if let Some(dataset) = take(args, "--dataset")? {
                args.extend(["--bridge-dataset".into(), dataset]);
            }
            args.extend(["--url".into(), url]);
        }
        "tools map draft" if input => {
            let source = take(args, "--input")?.unwrap();
            args.extend(["--connection".into(), source]);
        }
        "graph reason run"
        | "graph reason classify"
        | "graph reason dl-query"
        | "graph ontology parse"
        | "graph ontology module"
        | "graph ontology guards"
            if input =>
        {
            let file = take(args, "--input")?.unwrap();
            args.extend(["--file".into(), file]);
        }
        "graph ontology check" if input => {
            let file = take(args, "--input")?.unwrap();
            args.insert(0, file);
        }
        "dump" if option(args, "--output-dir").is_some() => {
            *handler = "backup";
            if let Some(format) = take(args, "--format")? {
                ensure!(format == "nq", "--output-dir requires N-Quads");
            }
            let dir = take(args, "--output-dir")?.unwrap();
            args.extend(["--out".into(), dir]);
        }
        "tools convert"
            if [
                "--mapping-kind",
                "--source",
                "--connection",
                "--max-json-mb",
                "--csvw-mode",
                "--csvw-check",
                "--csvw-errors",
                "--lookup",
                "--graph",
            ]
            .iter()
            .any(|v| option(args, v).is_some()) =>
        {
            let format = take(args, "--input-format")?
                .context("table mapping requires --input-format csv or tsv")?;
            ensure!(format == "csv" || format == "tsv", "expected csv or tsv");
            args.extend(["--input-format".into(), format]);
            if let Some(output) = take(args, "--output-format")? {
                args.extend(["--format".into(), output]);
            }
            *handler = "csv convert";
        }
        "graph reason explain"
        | "graph reason status"
        | "graph reason clear"
        | "graph reason diagnostics"
        | "graph reason diff"
            if remote =>
        {
            *handler = "infer";
            match path {
                "graph reason explain"
                    if option(args, "--why").is_none() && option(args, "--why-not").is_none() =>
                {
                    return Err(clap_error(
                        cmd,
                        cmd.get_color(),
                        ErrorKind::MissingRequiredArgument,
                        "expected --why or --why-not",
                    )
                    .into());
                }
                "graph reason status" => args.push("--status".into()),
                "graph reason clear" => args.push("--clear".into()),
                "graph reason diagnostics" => args.push("--check".into()),
                "graph reason diff" if option(args, "--diff").is_none() => {
                    let i = args
                        .iter()
                        .position(|a| a.to_str().is_some_and(|v| v.contains("..")))
                        .context("expected FROM..TO")?;
                    args.insert(i, "--diff".into());
                }
                _ => {}
            }
        }
        "graph reason run"
            if option(args, "--server").is_some()
                && !option(args, "--profile")
                    .and_then(|i| args.get(i + 1))
                    .is_some_and(|v| {
                        matches!(
                            v.to_str(),
                            Some("el" | "dl" | "ql" | "owl-el" | "owl-dl" | "owl-ql")
                        )
                    }) =>
        {
            if option(args, "--check").is_some() {
                return Err(clap_error(
                    cmd,
                    cmd.get_color(),
                    ErrorKind::ArgumentConflict,
                    "remote materialization does not support --check",
                )
                .into());
            }
            *handler = "infer"
        }
        "query"
            if option(args, "--reasoning")
                .and_then(|i| args.get(i + 1))
                .is_some_and(|v| v == "rdfs" || v == "auto") =>
        {
            *handler = "reason query"
        }
        "server secrets rekey" if switch(args, "--recovery-kit") => {
            *handler = "secrets recovery-kit"
        }
        "config edit" | "config diff" if store || catalog.is_some() => {
            *handler = "local-settings";
            args.insert(
                0,
                if path == "config edit" {
                    "edit"
                } else {
                    "diff"
                }
                .into(),
            );
        }
        "config set" if args.first().is_some_and(|v| v == "reason-query") => {
            args.remove(0);
            ensure!(
                store && option(args, "--query-default").is_some(),
                "reason-query requires --store and --query-default"
            );
            args.push("--query-only".into());
            *handler = "infer";
        }
        "config show" | "config set" | "config reset"
            if args
                .first()
                .is_some_and(|v| v == "quota" || v == "compaction" || v == "describe")
                && store =>
        {
            *handler = match args.remove(0).to_str() {
                Some("quota") => "quota",
                Some("compaction") => "compaction",
                _ => "describe-settings",
            };
            let changes = option(args, "--max-mb").is_some() || option(args, "--set").is_some();
            ensure!(
                changes == (path == "config set") && option(args, "--default").is_none(),
                "choose config show, set or reset for this operation"
            );
            if path == "config reset" {
                args.push("--default".into());
            }
        }
        "diff" => {
            let from = take(args, "--from")?.context("diff requires --from")?;
            let to = take(args, "--to")?.unwrap_or_else(|| "head".into());
            args.extend([from, to]);
        }
        "server live" => args.extend(["--path".into(), "/api/v1/server/live".into()]),
        "auth token create" if switch(args, "--offline") => *handler = "auth gen-token",
        "graph validate shacl" | "graph validate shex" if switch(args, "--parse-only") => {
            *handler = if path.ends_with("shacl") {
                "shacl parse"
            } else {
                "shex parse"
            };
            if let Some(file) = take(args, "--file")? {
                args.push(file);
            }
        }
        "log" if switch(args, "--changes") => *handler = "history",
        p if p.starts_with("dataset catalog ") => {
            if let Some(name) = take(args, "--dataset")? {
                args.insert(0, name);
            }
        }
        "dataset create" | "dataset delete" | "dataset rename" => {
            if let Some(name) = take(args, "--dataset")? {
                args.insert(0, name);
            }
            if path == "dataset rename"
                && let Some(to) = take(args, "--to")?
            {
                args.push(to);
            }
        }
        "dataset clone" if store => *handler = "clone",
        "dataset clone" => {
            let name = take(args, "--dataset")?.context("dataset clone needs --dataset NAME")?;
            let to = take(args, "--to")?.context("dataset clone needs --to NAME")?;
            args.extend([name, to]);
        }
        "config check" if args.first().is_some_and(|v| v == "fuseki") => {
            return Err(clap_error(
                cmd,
                cmd.get_color(),
                ErrorKind::InvalidSubcommand,
                "use sparkles config import fuseki FILE --check",
            )
            .into());
        }
        "config check"
            if args
                .first()
                .is_some_and(|v| !v.as_encoded_bytes().starts_with(b"-")) =>
        {
            *handler = "settings check"
        }
        "config show" | "config set" | "config reset"
            if args.first().is_some_and(|v| v == "validation") && store =>
        {
            args.remove(0);
            *handler = match path {
                "config show" => "settings validation status",
                "config set" => "settings validation set",
                _ => "settings validation disable",
            };
        }
        "config import fuseki" => {
            if option(args, "--check").is_none() {
                return Err(clap_error(
                    cmd,
                    cmd.get_color(),
                    ErrorKind::MissingRequiredArgument,
                    "config import fuseki requires --check",
                )
                .into());
            }
            args.insert(0, "fuseki".into());
        }
        "config show" if option(args, "--effective").is_some() => *handler = "config show",
        "config show" | "config edit" | "config set" | "config reset" | "config diff" => {
            if let Some(scope) = take(args, "--scope")? {
                ensure!(
                    scope == "server" && option(args, "--dataset").is_none(),
                    "--scope server excludes --dataset"
                );
                args.push("--global".into());
            } else if let Some(ds) = take(args, "--dataset")? {
                args.insert(0, ds);
            } else if path != "config diff" {
                return Err(clap_error(
                    cmd,
                    cmd.get_color(),
                    ErrorKind::MissingRequiredArgument,
                    "use --dataset NAME or --scope server",
                )
                .into());
            }
        }
        _ => {}
    }
    Ok(catalog)
}

fn controls(
    path: &str,
    handler: &str,
    args: &mut Args,
    cmd: &Command,
    non_interactive: bool,
) -> Result<()> {
    let preview = option(args, "--dry-run").is_some();
    let supports = |flag| cmd.get_arguments().any(|a| a.get_long() == Some(flag));
    ensure!(
        !preview || supports("dry-run"),
        "unsupported-preview: {path} has no dry run"
    );
    let yes = if supports("yes") {
        option(args, "--yes").is_some()
    } else {
        switch(args, "--yes")
    };
    if yes && handler.starts_with("graphrag ") && option(args, "--confirm").is_none() {
        args.push("--confirm".into());
    }
    let destructive = super::routes::DESTRUCTIVE.contains(&path)
        || option(args, "--overwrite").is_some()
        || path == "backup repo locks" && option(args, "--break").is_some();
    if destructive && !preview && !yes {
        ensure!(
            !non_interactive && std::io::stdin().is_terminal(),
            "confirmation required, pass --yes to {path}"
        );
        eprint!("Confirm {path}? [y/N] ");
        std::io::stderr().flush()?;
        let mut answer = String::new();
        std::io::stdin().read_line(&mut answer)?;
        ensure!(matches!(answer.trim(), "y" | "yes"), "cancelled");
        if supports("yes") {
            args.push("--yes".into());
        }
    }
    Ok(())
}

fn flags(path: &str, handler: &str, args: &mut Args, cmd: &Command) -> Result<()> {
    let supports = |flag| cmd.get_arguments().any(|a| a.get_long() == Some(flag));
    if handler == "native" {
        let mut target = vec![path.into()];
        for key in ["--server", "--dataset", "--log-format", "--color"] {
            if let Some(value) = take(args, key)? {
                target.extend([key.into(), value]);
            }
        }
        for key in ["--non-interactive", "--insecure-http"] {
            if switch(args, key) {
                target.push(key.into());
            }
        }
        target.push("--".into());
        target.append(args);
        *args = target;
        return Ok(());
    }
    let preview = option(args, "--dry-run").is_some();
    if matches!(path, "load" | "patch")
        && let Some(format) = take(args, "--format")?
    {
        ensure!(format == "json", "use --input-format for the input syntax");
        if !preview {
            args.extend(["--receipt".into(), "json".into()]);
        }
        if path == "load" && option(args, "--quiet").is_none() {
            args.push("--quiet".into());
        }
    } else if (handler.starts_with("settings ") && !handler.starts_with("settings validation ")
        || supports("json") && !supports("format") && !supports("results"))
        && let Some(format) = take(args, "--format")?
    {
        ensure!(format == "json", "expected --format json");
        args.push("--json".into());
    }
    for arg in args.iter_mut().take_while(|a| *a != "--") {
        let Some(word) = arg.to_str() else { continue };
        let new = match word {
            "--definition" if matches!(handler, "queries put" | "algo projections put") => "--json",
            "--store" => "--loc",
            "--mount" if matches!(path, "serve" | "config check" | "config show") => "--loc",
            "--data-dir" if supports("data") && !supports("data-dir") => "--data",
            "--input" if path == "dataset archive import" => "--from-archive",
            "--input" if supports("data") && !supports("input") => "--data",
            "--input-format" if matches!(path, "load" | "patch") => "--format",
            "--file" if handler == "rsparql" => "--query",
            "--file" if handler == "rupdate" => "--update",
            "--format" if supports("results") && !supports("format") => "--results",
            "--output" | "-o" if supports("out") && !supports("output") => "--out",
            _ => continue,
        };
        *arg = new.into();
    }
    Ok(())
}

fn root_index(cmd: &Command, args: &[OsString]) -> usize {
    let mut i = 1;
    while let Some(word) = args
        .get(i)
        .and_then(|w| w.to_str())
        .and_then(|w| w.strip_prefix("--"))
    {
        if word == "version" || word == "help" {
            break;
        }
        let Some(arg) = cmd
            .get_arguments()
            .find(|a| a.get_long() == Some(word.split('=').next().unwrap()))
        else {
            break;
        };
        i += 1 + usize::from(arg.get_action().takes_values() && !word.contains('='));
    }
    i
}

pub(crate) fn parse(mut args: Args) -> Result<(Command, ArgMatches, Option<sparkles::Catalog>)> {
    let color_choice =
        super::style::prescan_color_choice(&args, std::env::var_os("SPARKLES_COLOR").as_deref());
    super::style::init(color_choice);
    let clap_color = super::style::clap_color_choice_from_env(color_choice);
    let mut public = super::style::apply_clap_color(surface::command(false), clap_color);
    let mut positional = false;
    args = args
        .into_iter()
        .flat_map(|arg| {
            if arg == "--" {
                positional = true;
            }
            if !positional
                && let Some((key, value)) = arg.to_str().and_then(|v| v.split_once('='))
                && matches!(
                    key,
                    "--data-dir"
                        | "--config"
                        | "--branch"
                        | "--break"
                        | "--color"
                        | "--store"
                        | "--dataset"
                        | "--server"
                        | "--url"
                        | "--format"
                        | "--input-format"
                        | "--endpoint"
                        | "--file"
                        | "--input"
                        | "--scope"
                        | "--from"
                        | "--to"
                        | "--output"
                        | "--mount"
                        | "--output-dir"
                        | "--definition"
                        | "--reasoning"
                        | "--profile"
                        | "--why"
                        | "--why-not"
                        | "--output-format"
                )
            {
                return vec![OsString::from(key), OsString::from(value)];
            }
            vec![arg]
        })
        .collect();
    let first = root_index(&public, &args).min(args.len());
    if first + 1 < args.len() && (args[first] == "--version" || args[first] == "-V") {
        args.splice(first..=first, ["tools".into(), "version".into()]);
    }
    let at = |n: usize| args.get(first + n).and_then(|s| s.to_str());
    if at(0) == Some("help") && at(1) == Some("--search") {
        let term = at(2).context("help --search needs a term")?;
        ensure!(args.len() == first + 3, "help --search takes one term");
        report::read_stdout(|out| {
            for line in surface::search(term) {
                writeln!(out, "{line}")?;
            }
            Ok(())
        })?;
        std::process::exit(0);
    }
    if at(0) == Some("help") && at(1) == Some("--all") {
        if option(&args[first + 2..], "--format").is_some() {
            let mut flags = args[first + 2..].to_vec();
            let format = take(&mut flags, "--format")?.unwrap();
            ensure!(
                flags.is_empty() && (format == "json" || format == "jsonl"),
                "expected --format json or jsonl"
            );
            super::discovery::run(format == "jsonl")?;
        } else {
            ensure!(
                args.len() == first + 2,
                "unexpected argument after help --all"
            );
            report::read_stdout(|out| {
                for (path, _, _) in ROUTES {
                    if path
                        .split_whitespace()
                        .try_fold(&public, |c, w| c.find_subcommand(w))
                        .is_some()
                    {
                        writeln!(out, "{path}")?;
                    }
                }
                Ok(())
            })?;
        }
        std::process::exit(0);
    }
    if (args
        .iter()
        .take_while(|w| *w != "--")
        .any(|w| w == "--help" || w == "-h")
        || matches!(at(0), None | Some("help" | "--version" | "-V")))
        && let Err(err) = public.try_get_matches_from_mut(&args)
    {
        report::usage(err)
    }
    let mut cmd = &public;
    let mut end = first;
    let mut inherited = Vec::new();
    while let Some(word) = args.get(end).and_then(|s| s.to_str()) {
        if let Some(next) = cmd.find_subcommand(word) {
            cmd = next;
            end += 1;
            if !cmd.has_subcommands() {
                break;
            }
        } else if let Some(flag) = word.strip_prefix("--").filter(|_| end > first) {
            // Options inherited from the group may precede its operation.
            let Some(arg) = cmd
                .get_subcommands()
                .flat_map(|child| child.get_arguments())
                .find(|a| {
                    a.get_long() == Some(flag.split('=').next().unwrap())
                        && (a.is_global_set()
                            || flag == "format"
                            || matches!(
                                a.get_id().as_str(),
                                "instance-profile" | "instance-config"
                            ))
                })
            else {
                break;
            };
            let count = 1 + usize::from(arg.get_action().takes_values() && !flag.contains('='));
            if end + count > args.len() {
                break;
            }
            inherited.extend(args.drain(end..end + count));
        } else {
            break;
        }
    }
    let path = args[first..end]
        .iter()
        .filter_map(|s| s.to_str())
        .collect::<Vec<_>>()
        .join(" ");
    let Some(&(_, mut handler, _)) = ROUTES.iter().find(|(p, _, _)| *p == path) else {
        #[cfg(feature = "ontology")]
        if path == "robot" {
            let message = match args.get(end).and_then(|s| s.to_str()) {
                Some(sub) => super::commands::robot::unsupported_command_message(sub),
                None => super::commands::robot::missing_command_message(),
            };
            return Err(
                clap_error(&public, clap_color, ErrorKind::InvalidSubcommand, message).into(),
            );
        }
        let term = args.get(first).and_then(|s| s.to_str()).unwrap_or_default();
        let hint = super::routes::HINTS
            .iter()
            .find(|(old, _)| *old == term)
            .map_or("", |(_, hint)| *hint);
        return Err(clap_error(
            &public,
            clap_color,
            ErrorKind::InvalidSubcommand,
            format!("unknown or incomplete command {term:?}. {hint}\nRun sparkles help --all."),
        )
        .into());
    };
    let mut tail = inherited;
    tail.extend(args.split_off(end));
    args.truncate(first);
    // Color applies to the entire chain, even when supplied on a later step.
    let color = take(&mut tail, "--color")?;
    let mut step_end = tail.len();
    if cmd.get_arguments().any(|a| a.is_trailing_var_arg_set())
        && let Some(step) = positional_indices(cmd, &tail).find(|&i| {
            let word = tail[i].to_str();
            #[cfg(feature = "ontology")]
            if path.starts_with("robot ") {
                return word.is_some_and(super::commands::robot::is_chain_command);
            }
            matches!(
                word,
                Some("reason" | "reduce" | "relax" | "materialize" | "classify" | "check")
            )
        })
    {
        step_end = step;
    }
    // Each subsequent step owns its flags, including its reasoning profile.
    // Keep them out of first-step target selection and option translation.
    let chain = tail.split_off(step_end);
    // Check scoped globals at the selected leaf, even if supplied before
    // the root or inherited from a parent group.
    for word in args[1..]
        .iter()
        .chain(tail.iter().take_while(|a| *a != "--"))
    {
        let Some(flag) = word
            .to_str()
            .and_then(|s| s.strip_prefix("--"))
            .map(|s| s.split('=').next().unwrap())
        else {
            continue;
        };
        if matches!(flag, "loc" | "data" | "results" | "out" | "global")
            || flag == "json" && !path.starts_with("catalog ")
        {
            return Err(clap_error(
                cmd,
                clap_color,
                ErrorKind::UnknownArgument,
                format!("retired option, see sparkles help {path}"),
            )
            .into());
        }
        let public_arg = cmd.get_arguments().find(|a| {
            a.get_long() == Some(flag)
                || a.get_visible_aliases()
                    .is_some_and(|aliases| aliases.contains(&flag))
        });
        if flag == "dry-run" && public_arg.is_none() {
            anyhow::bail!("unsupported-preview: {path} has no dry run");
        }
        if !public_arg.is_some_and(|arg| surface::accepts(cmd, arg)) {
            return Err(clap_error(
                cmd,
                clap_color,
                ErrorKind::UnknownArgument,
                format!("unexpected argument '--{flag}' for {path}"),
            )
            .into());
        }
    }
    let non_interactive = option(&args, "--non-interactive").is_some()
        || option(&tail, "--non-interactive").is_some();
    ensure!(
        super::routes::MUTATIONS.contains(&path.as_str()) || option(&tail, "--yes").is_none(),
        "--yes is only valid for mutations"
    );
    let operands = tail
        .iter()
        .position(|v| v == "--")
        .map(|i| tail.split_off(i))
        .unwrap_or_default();
    // Resolve variants after removing common global flags that could obscure
    // a leading positional setting or operation.
    let yes = switch(&mut tail, "--yes");
    super::target::expand(cmd, &path, &mut args, &mut tail)?;
    let catalog_target = cmd.get_arguments().any(|a| a.get_id() == "catalog-dir");
    let mut catalog = resolve(cmd, &path, catalog_target, &mut handler, &mut tail)?;
    if let Some(target) = &mut catalog
        && let Some((name, branch)) = target.name.split_once('@')
    {
        ensure!(sparkles::branch::valid_name(branch), "invalid branch name");
        let explicit = [&args, &tail]
            .into_iter()
            .find_map(|a| option(a, "--branch").and_then(|i| a.get(i + 1)));
        if let Some(selected) = explicit {
            if selected != branch {
                return Err(conflict(
                    cmd,
                    "--dataset and --branch select different branches",
                ));
            }
        } else {
            tail.extend(["--branch".into(), branch.into()]);
        }
        target.name = name.to_owned();
    }
    let mut typed = Cli::command();
    if option(&tail, "--server")
        .and_then(|i| tail.get(i + 1))
        .is_some_and(|s| s.as_encoded_bytes().starts_with(b"@desktop/"))
    {
        // Ignore even conflicting ambient certificate and hardware-token
        // settings. Desktop streams use only the negotiated capability.
        for &id in super::tls::IDENTITY_FLAGS {
            typed = typed.mut_arg(id, |arg| arg.env(None::<&str>));
        }
    }
    typed.build();
    let mut typed = super::style::apply_clap_color(typed, clap_color);
    let leaf = handler
        .split_whitespace()
        .try_fold(&typed, |c, w| c.find_subcommand(w))
        .context("command unavailable in this build")?;
    if yes {
        tail.push("--yes".into());
    }
    if let Some(color) = color {
        // Restore `--color` in the root global position before the subcommand so
        // trailing var-arg parsers (such as ontology chains) never swallow it.
        args.extend(["--color".into(), color]);
    }
    if non_interactive && path == "config edit" {
        return Err(clap_error(
            leaf,
            clap_color,
            ErrorKind::ArgumentConflict,
            "--non-interactive refuses to launch an editor. Use config set or apply.",
        )
        .into());
    }
    controls(&path, handler, &mut tail, leaf, non_interactive)?;
    flags(&path, handler, &mut tail, leaf)?;
    for word in handler.split_whitespace() {
        args.push(OsStr::new(word).to_owned());
        // These typed groups own non-global options that the public tree
        // exposes at each leaf. Keep their values with the owning group.
        if matches!(word, "graphql" | "graphrag") {
            let parent = typed.find_subcommand(word).unwrap();
            let mut i = 0;
            while i < tail.len() && tail[i] != "--" {
                let Some(flag) = tail[i].to_str().and_then(|v| v.strip_prefix("--")) else {
                    i += 1;
                    continue;
                };
                let Some(arg) = parent.get_arguments().find(|a| {
                    !a.is_global_set() && a.get_long() == Some(flag.split('=').next().unwrap())
                }) else {
                    i += 1;
                    continue;
                };
                let n = 1 + usize::from(arg.get_action().takes_values() && !flag.contains('='));
                ensure!(i + n <= tail.len(), "missing value after --{flag}");
                args.extend(tail.drain(i..i + n));
            }
        }
    }
    args.extend(tail);
    args.extend(operands);
    args.extend(chain);
    let mut matches = typed.try_get_matches_from_mut(&args)?;
    let mut guard = None;
    if let Some(CatalogTarget { dir, name, acquire }) = catalog {
        use clap::FromArgMatches;
        if let super::Cmd::Load(load) = Cli::from_arg_matches(&matches)?.cmd {
            load.validate_inputs()?;
        }
        ensure!(dir.is_dir(), "no such catalog {}", dir.display());
        if acquire {
            guard = Some(sparkles::Catalog::open_deferred(&dir, Default::default())?.0);
        }
        let db = sparkles::Catalog::inspect(dir)?
            .into_iter()
            .find(|d| d.name == name)
            .and_then(|d| d.path)
            .context("no such persistent dataset")?;
        let i = option(&args, "--loc").context("catalog target requires a store")?;
        args[i + 1] = db.into_os_string();
        matches = typed.try_get_matches_from_mut(args)?;
    }
    Ok((typed, matches, guard))
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::FromArgMatches;
    fn parse_line(line: &str) -> Result<Cli> {
        let (_, mut matches, _guard) =
            parse(line.split_whitespace().map(OsString::from).collect())?;
        Ok(Cli::from_arg_matches_mut(&mut matches)?)
    }
    #[test]
    fn every_destructive_operation_requires_explicit_consent() {
        let command = Command::new("test");
        assert_eq!(super::super::routes::DESTRUCTIVE.len(), 34);
        for &path in super::super::routes::DESTRUCTIVE {
            assert!(super::super::routes::MUTATIONS.contains(&path), "{path}");
            let err = controls(path, "", &mut vec![], &command, true).unwrap_err();
            assert!(err.to_string().contains("confirmation required"), "{path}");
            controls(path, "", &mut vec!["--yes".into()], &command, true).unwrap();
        }
    }

    #[cfg(feature = "default")]
    #[test]
    fn noninteractive_dispatch_blocks_every_destructive_leaf() {
        std::thread::Builder::new()
            .stack_size(crate::THREAD_STACK)
            .spawn(|| {
                for &path in super::super::routes::DESTRUCTIVE {
                    let target = if path == "config reset" {
                        " --scope server"
                    } else {
                        ""
                    };
                    let line = format!("sparkles --non-interactive {path}{target}");
                    let Err(err) = parse_line(&line) else {
                        panic!("accepted {line}")
                    };
                    assert!(
                        err.to_string().contains("confirmation required"),
                        "{line}: {err}"
                    );
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn dispatches_public_paths_and_rejects_ambiguous_writes() {
        std::thread::Builder::new()
            .stack_size(crate::THREAD_STACK)
            .spawn(|| {
                for line in [
                    "sparkles server ready --server http://localhost",
                    "sparkles graph stored get q --store db --version 1",
                    "sparkles query --store=db --format=json ASK{}",
                    "sparkles update --server http://localhost --dataset books --format json CLEAR",
                    "sparkles log --store db --changes --from 1",
                    "sparkles diff --store db --from 1 --to head",
                    "sparkles dataset list --data-dir data --format json",
                    "sparkles --color always dataset list --data-dir data",
                    "sparkles dataset list --color=never --data-dir data",
                    "sparkles dataset stats --server http://localhost --dataset books --color=always",
                    "sparkles tools version",
                ] {
                    parse_line(line).unwrap_or_else(|e| panic!("{line}: {e:#}"));
                }
                for line in [
                    "sparkles update --store db --server http://localhost --dataset books CLEAR",
                    "sparkles patch --dry-run --store db --dataset books p.rdfp",
                    "sparkles dataset delete --non-interactive --data-dir db books",
                    "sparkles query --store db --dry-run ASK{}",
                    "sparkles query --loc db ASK{}",
                    "sparkles tools openapi --cache-mb 1",
                    "sparkles tools convert --out data.nt",
                    "sparkles graph reason explain --server http://localhost --dataset books",
                    "sparkles graph reason run --server http://localhost --dataset books --clear",
                ] {
                    assert!(parse_line(line).is_err(), "{line}");
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn color_before_positional_config_routes_to_handler() {
        use super::super::style::ColorChoice;

        std::thread::Builder::new()
            .stack_size(crate::THREAD_STACK)
            .spawn(|| {
                for line in [
                    "sparkles config show --color never quota --store db",
                    "sparkles config show --color=never quota --store db",
                    "sparkles config --color never show quota --store db",
                ] {
                    let cli = parse_line(line).unwrap_or_else(|e| panic!("{line}: {e:#}"));
                    assert!(
                        matches!(cli.cmd, crate::Cmd::Quota(_)),
                        "{line} did not route to Quota"
                    );
                    assert_eq!(cli.color, ColorChoice::Never, "{line}");
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn color_never_suppresses_clap_color_on_help_and_errors() {
        std::thread::Builder::new()
            .stack_size(crate::THREAD_STACK)
            .spawn(|| {
                let (typed_never, _, _) = parse(
                    ["sparkles", "--color", "never", "tools", "version"]
                        .into_iter()
                        .map(OsString::from)
                        .collect(),
                )
                .unwrap();
                assert_eq!(typed_never.get_color(), clap::ColorChoice::Never);
                let query_sub = typed_never.find_subcommand("query").unwrap();
                assert_eq!(query_sub.get_color(), clap::ColorChoice::Never);

                let (typed_always, _, _) = parse(
                    ["sparkles", "tools", "version", "--color=always"]
                        .into_iter()
                        .map(OsString::from)
                        .collect(),
                )
                .unwrap();
                assert_eq!(typed_always.get_color(), clap::ColorChoice::Always);

                // Verify public Clap help and error paths receive ColorChoice::Never
                // on both root and nested subcommands and render zero ANSI escapes.
                let mut public_never = super::super::style::apply_clap_color(
                    surface::command(false),
                    clap::ColorChoice::Never,
                );
                let help_err = public_never
                    .try_get_matches_from_mut(["sparkles", "--color", "never", "query", "--help"])
                    .unwrap_err();
                assert_eq!(help_err.kind(), ErrorKind::DisplayHelp);
                let help_ansi = help_err.render().ansi().to_string();
                assert!(
                    !help_ansi.contains('\x1b'),
                    "Clap help with --color never leaked ANSI: {help_ansi:?}"
                );
                let query_public = public_never.find_subcommand("query").unwrap();
                assert_eq!(query_public.get_color(), clap::ColorChoice::Never);

                let missing_err = typed_never
                    .clone()
                    .try_get_matches_from_mut(["sparkles", "query", "--at"])
                    .unwrap_err();
                assert_eq!(missing_err.kind(), ErrorKind::InvalidValue);
                let err_ansi = missing_err.render().ansi().to_string();
                assert!(
                    !err_ansi.contains('\x1b'),
                    "Clap error with --color never leaked ANSI: {err_ansi:?}"
                );
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[cfg(feature = "ontology")]
    #[test]
    fn robot_subcommands_chaining_color_and_unsupported_commands() {
        use super::super::commands::robot::{RobotCmd, SUPPORTED_COMMANDS};
        use super::super::style::ColorChoice;

        std::thread::Builder::new()
            .stack_size(crate::THREAD_STACK)
            .spawn(|| {
                let reason = parse_line(
                    "sparkles robot reason -r ELK -i in.ofn relax reduce -o out.ofn",
                )
                .unwrap();
                let crate::Cmd::Robot {
                    cmd: RobotCmd::Reason(r),
                } = reason.cmd
                else {
                    panic!("expected RobotCmd::Reason");
                };
                assert_eq!(r.reasoner.as_deref(), Some("ELK"));
                assert_eq!(r.io.input, Some(PathBuf::from("in.ofn")));
                assert_eq!(r.io.rest, vec!["relax", "reduce", "-o", "out.ofn"]);

                for line in [
                    "sparkles robot reduce -i in.ofn -o out.ofn",
                    "sparkles robot relax -i in.ofn -o out.ofn",
                    "sparkles robot materialize -i in.ofn -t BFO:0000050 -o out.ofn",
                    "sparkles robot convert -i in.ofn -o out.owl",
                    "sparkles robot convert -i in.ofn -f ttl -o out.txt",
                    "sparkles robot extract -i in.ofn --method BOT --term http://ex.org/A -o out.ofn",
                    "sparkles robot extract -i in.ofn -m STAR -T terms.txt reason -r ELK -o out.ofn",
                    "sparkles robot validate-profile -i in.ofn --profile EL",
                ] {
                    let cli = parse_line(line).unwrap_or_else(|e| panic!("{line}: {e:#}"));
                    assert!(matches!(cli.cmd, crate::Cmd::Robot { .. }), "{line}");
                }

                // `--color never` works in every global/group/subcommand position without
                // leaking into trailing chain args.
                for line in [
                    "sparkles --color never robot reason -r ELK -i in.ofn relax reduce -o out.ofn",
                    "sparkles robot --color never reason -r ELK -i in.ofn relax reduce -o out.ofn",
                    "sparkles robot --color=never reason -r ELK -i in.ofn relax reduce -o out.ofn",
                    "sparkles robot reason --color never -r ELK -i in.ofn relax reduce -o out.ofn",
                    "sparkles robot reason --input in.ofn relax --color never reduce -o out.ofn",
                ] {
                    let cli = parse_line(line).unwrap_or_else(|e| panic!("{line}: {e:#}"));
                    assert_eq!(cli.color, ColorChoice::Never, "{line}");
                    let crate::Cmd::Robot {
                        cmd: RobotCmd::Reason(r),
                    } = cli.cmd
                    else {
                        panic!("expected RobotCmd::Reason for {line}");
                    };
                    assert_eq!(r.io.input, Some(PathBuf::from("in.ofn")));
                    assert_eq!(r.io.rest, vec!["relax", "reduce", "-o", "out.ofn"]);
                }

                // Unsupported real ROBOT commands fail cleanly with supported list.
                for unsupported in [
                    "merge",
                    "verify",
                    "filter",
                    "annotate",
                    "report",
                    "export-prefixes",
                    "python",
                ] {
                    let line = format!("sparkles robot {unsupported} -i a.owl -o b.owl");
                    let err = parse_line(&line)
                        .err()
                        .unwrap_or_else(|| panic!("expected error for {line}"))
                        .downcast::<clap::Error>()
                        .unwrap();
                    assert_eq!(err.kind(), ErrorKind::InvalidSubcommand);
                    let msg = err.to_string();
                    assert!(
                        msg.contains(&format!("unsupported ROBOT command \"{unsupported}\"")),
                        "{msg}"
                    );
                    for name in SUPPORTED_COMMANDS {
                        assert!(msg.contains(name), "missing {name} in: {msg}");
                    }
                }

                // Unknown non-ROBOT subcommand also lists supported commands.
                let err = parse_line("sparkles robot not-a-cmd")
                    .err()
                    .unwrap()
                    .downcast::<clap::Error>()
                    .unwrap();
                assert_eq!(err.kind(), ErrorKind::InvalidSubcommand);
                assert!(err.to_string().contains("unknown ROBOT command \"not-a-cmd\""));
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[cfg(feature = "ontology")]
    #[test]
    fn color_flag_stays_out_of_trailing_ontology_chain_args() {
        use super::super::commands::ontology::OntologyCmd;
        use super::super::style::ColorChoice;

        std::thread::Builder::new()
            .stack_size(crate::THREAD_STACK)
            .spawn(|| {
                let cli = parse_line(
                    "sparkles graph ontology reason --color never --input x.owl relax reduce --output y.omn",
                )
                .unwrap();
                assert_eq!(cli.color, ColorChoice::Never);
                let crate::Cmd::Ontology {
                    cmd: OntologyCmd::Reason(reason),
                } = cli.cmd
                else {
                    panic!("expected OntologyCmd::Reason");
                };
                assert_eq!(reason.io.input, Some(PathBuf::from("x.owl")));
                assert_eq!(reason.io.rest, vec!["relax", "reduce", "--output", "y.omn"]);

                let cli = parse_line(
                    "sparkles graph ontology reason --input x.owl check --profile el --color=never",
                )
                .unwrap();
                assert_eq!(cli.color, ColorChoice::Never);
                let crate::Cmd::Ontology {
                    cmd: OntologyCmd::Reason(reason),
                } = cli.cmd
                else {
                    panic!("expected OntologyCmd::Reason");
                };
                assert_eq!(reason.io.rest, vec!["check", "--profile", "el"]);
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn dispatch_errors_attach_configured_clap_color_policy() {
        std::thread::Builder::new()
            .stack_size(crate::THREAD_STACK)
            .spawn(|| {
                // Unknown subcommand path (dispatch.rs invalid subcommand) and
                // unexpected argument path (dispatch.rs leaf argument check).
                for (args_always, args_never, expected_kind) in [
                    (
                        vec!["sparkles", "--color", "always", "no-such-command"],
                        vec!["sparkles", "--color", "never", "no-such-command"],
                        ErrorKind::InvalidSubcommand,
                    ),
                    (
                        vec![
                            "sparkles",
                            "--color",
                            "always",
                            "tools",
                            "openapi",
                            "--cache-mb",
                            "1",
                        ],
                        vec![
                            "sparkles",
                            "--color",
                            "never",
                            "tools",
                            "openapi",
                            "--cache-mb",
                            "1",
                        ],
                        ErrorKind::UnknownArgument,
                    ),
                ] {
                    let err_always = parse(args_always.iter().map(OsString::from).collect())
                        .err()
                        .expect("expected error for --color always")
                        .downcast::<clap::Error>()
                        .expect("expected clap::Error for --color always");
                    assert_eq!(err_always.kind(), expected_kind);
                    let styled = err_always.render().ansi().to_string();
                    assert!(
                        styled.contains('\x1b'),
                        "expected ANSI styling under --color always for {args_always:?}, got: {styled:?}"
                    );

                    let err_never = parse(args_never.iter().map(OsString::from).collect())
                        .err()
                        .expect("expected error for --color never")
                        .downcast::<clap::Error>()
                        .expect("expected clap::Error for --color never");
                    assert_eq!(err_never.kind(), expected_kind);
                    let plain = err_never.render().ansi().to_string();
                    assert!(
                        !plain.contains('\x1b'),
                        "unexpected ANSI styling under --color never for {args_never:?}, got: {plain:?}"
                    );
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[cfg(feature = "reasoning")]
    #[test]
    fn graph_reason_export_routes_through_reason_and_help_hides_overlap() {
        use super::super::commands::reason::ReasonCmd;

        std::thread::Builder::new()
            .stack_size(crate::THREAD_STACK)
            .spawn(|| {
                let count_cli = parse_line(
                    "sparkles graph reason export --store db --profile owl-rl --count-only --format json",
                )
                .unwrap();
                let crate::Cmd::Reason {
                    cmd: ReasonCmd::Export(exp),
                } = count_cli.cmd
                else {
                    panic!("expected ReasonCmd::Export");
                };
                assert_eq!(exp.loc, PathBuf::from("db"));
                assert_eq!(exp.profile.as_deref(), Some("owl-rl"));
                assert!(exp.count_only);
                assert!(exp.output.is_none());
                assert_eq!(exp.format, "json");

                let out_cli = parse_line(
                    "sparkles graph reason export --store db --output derived.nt --quiet",
                )
                .unwrap();
                let crate::Cmd::Reason {
                    cmd: ReasonCmd::Export(exp),
                } = out_cli.cmd
                else {
                    panic!("expected ReasonCmd::Export");
                };
                assert_eq!(exp.loc, PathBuf::from("db"));
                assert_eq!(exp.output, Some(PathBuf::from("derived.nt")));
                assert!(exp.quiet.quiet);

                let stdout_cli =
                    parse_line("sparkles graph reason export --store db --output -").unwrap();
                let crate::Cmd::Reason {
                    cmd: ReasonCmd::Export(exp),
                } = stdout_cli.cmd
                else {
                    panic!("expected ReasonCmd::Export for stdout");
                };
                assert_eq!(exp.output, Some(PathBuf::from("-")));
                assert!(!exp.count_only);

                // Local `graph reason run` defaults to `auto` and accepts `--check`.
                let local_run = parse_line("sparkles graph reason run --store db --check").unwrap();
                let crate::Cmd::Reason { cmd } = local_run.cmd else {
                    panic!("expected ReasonCmd::Run");
                };
                let crate::Cmd::Infer(infer) = cmd.route().unwrap() else {
                    panic!("expected routed Cmd::Infer");
                };
                assert_eq!(infer.args.run.profile.as_deref(), Some("auto"));
                assert!(infer.args.run.check);

                // Remote `graph reason run` routes through `infer` (server defaults to RDFS)
                // and rejects `--check`. `--server`/`--dataset` come from `OwlOptions`.
                #[cfg(feature = "ontology")]
                {
                    let remote_run = parse_line(
                        "sparkles graph reason run --server http://localhost --dataset ds",
                    )
                    .unwrap();
                    let crate::Cmd::Infer(remote_infer) = remote_run.cmd else {
                        panic!("expected remote Cmd::Infer");
                    };
                    assert!(remote_infer.args.run.profile.is_none());
                    assert_eq!(
                        remote_infer.remote.server.as_deref(),
                        Some("http://localhost")
                    );
                    assert_eq!(remote_infer.remote.dataset.as_deref(), Some("ds"));

                    let remote_check_err = parse_line(
                        "sparkles graph reason run --server http://localhost --dataset ds --check",
                    )
                    .err()
                    .expect("remote --check must fail")
                    .downcast::<clap::Error>()
                    .expect("expected clap::Error");
                    assert_eq!(remote_check_err.kind(), ErrorKind::ArgumentConflict);
                    assert!(
                        remote_check_err
                            .to_string()
                            .contains("remote materialization does not support --check"),
                        "unexpected error: {remote_check_err}"
                    );
                }

                for bad in [
                    "sparkles graph reason export --server http://localhost --dataset ds --count-only",
                    "sparkles graph reason export --store db --dry-run --count-only",
                    "sparkles graph reason export --store db",
                    "sparkles graph reason export --store db --count-only --output derived.nt",
                ] {
                    assert!(parse_line(bad).is_err(), "{bad}");
                }

                // Retired and internal-only spellings are rejected on the public CLI surface.
                for (retired, expected_hint) in [
                    ("sparkles infer --store db --status", Some("sparkles graph reason")),
                    (
                        "sparkles infer export --store db --count-only",
                        Some("sparkles graph reason"),
                    ),
                    (
                        "sparkles reason export --store db --count-only",
                        Some("sparkles graph reason"),
                    ),
                    ("sparkles graph ontology classify --store db", None),
                    (
                        "sparkles graph ontology dl-query ex:Animal --store db",
                        None,
                    ),
                ] {
                    let err = parse_line(retired)
                        .err()
                        .unwrap_or_else(|| panic!("public CLI unexpectedly accepted: {retired}"))
                        .downcast::<clap::Error>()
                        .unwrap_or_else(|e| panic!("expected clap::Error for {retired}: {e:#}"));
                    assert_eq!(err.kind(), ErrorKind::InvalidSubcommand, "{retired}");
                    if let Some(hint) = expected_hint {
                        assert!(
                            err.to_string().contains(hint),
                            "missing hint {hint:?} for {retired}: {err}"
                        );
                    }
                }

                #[cfg(feature = "ontology")]
                {
                    use super::super::commands::ontology::OntologyCmd;

                    let classify_cli =
                        parse_line("sparkles graph reason classify --store db").unwrap();
                    let crate::Cmd::Reason { cmd } = classify_cli.cmd else {
                        panic!("expected ReasonCmd::Classify");
                    };
                    assert!(matches!(
                        cmd.route().unwrap(),
                        crate::Cmd::Ontology {
                            cmd: OntologyCmd::Classify(_)
                        }
                    ));

                    let dl_cli =
                        parse_line("sparkles graph reason dl-query ex:Animal --store db").unwrap();
                    let crate::Cmd::Reason { cmd } = dl_cli.cmd else {
                        panic!("expected ReasonCmd::DlQuery");
                    };
                    assert!(matches!(
                        cmd.route().unwrap(),
                        crate::Cmd::Ontology {
                            cmd: OntologyCmd::DlQuery(_)
                        }
                    ));
                }

                let mut public = surface::command(false);
                assert!(public.find_subcommand("infer").is_none());
                let graph = public.find_subcommand_mut("graph").unwrap();
                let reason_help = graph
                    .find_subcommand_mut("reason")
                    .unwrap()
                    .render_help()
                    .to_string();
                assert!(
                    reason_help
                        .lines()
                        .any(|line| line.trim_start().starts_with("export")),
                    "graph reason help missing export: {reason_help}"
                );
                #[cfg(feature = "ontology")]
                {
                    let onto = graph.find_subcommand("ontology").unwrap();
                    assert!(onto.find_subcommand("classify").is_none());
                    assert!(onto.find_subcommand("dl-query").is_none());
                }
                for (term, expected) in [
                    ("reason export", "reason export    Use sparkles graph reason export."),
                    ("infer export", "infer export    Use sparkles graph reason export."),
                    (
                        "ontology classify",
                        "ontology classify    Use sparkles graph reason classify.",
                    ),
                    (
                        "ontology dl-query",
                        "ontology dl-query    Use sparkles graph reason dl-query.",
                    ),
                ] {
                    assert!(
                        surface::search(term).any(|line| line == expected),
                        "missing search hint for {term:?}: expected {expected:?}"
                    );
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }
}

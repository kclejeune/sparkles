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

type Args = Vec<OsString>;

fn option(args: &[OsString], flag: &str) -> Option<usize> {
    args.iter()
        .take_while(|word| *word != "--")
        .position(|word| word == flag)
}

fn take(args: &mut Args, flag: &str) -> Result<Option<OsString>> {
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

fn switch(args: &mut Args, flag: &str) -> bool {
    if let Some(i) = option(args, flag) {
        args.remove(i);
        true
    } else {
        false
    }
}

fn resolve(
    path: &str,
    catalog_target: bool,
    handler: &mut &'static str,
    args: &mut Args,
) -> Result<Option<sparkles::Catalog>> {
    let mut catalog = None;
    let has = |k| option(args, k).is_some();
    let endpoint = has("--endpoint");
    let store = has("--store");
    let input = has("--input");
    let dir = has("--data-dir");
    let offline = has("--offline");
    let local = store || dir || input || offline || endpoint;
    let everyday = matches!(
        path,
        "load" | "query" | "update" | "patch" | "dump" | "log" | "diff"
    );
    if path == "serve" && store {
        return Err(
            clap::Error::raw(ErrorKind::UnknownArgument, "serve uses --mount NAME=PATH\n").into(),
        );
    }
    if path == "graph reason run" && store && has("--server") {
        return Err(clap::Error::raw(
            ErrorKind::ArgumentConflict,
            "--store conflicts with --server\n",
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
    if dir && (everyday || catalog_target) {
        ensure!(
            !store && !has("--server"),
            "--data-dir conflicts with --store and --server"
        );
        let dir = PathBuf::from(take(args, "--data-dir")?.unwrap());
        let name = take(args, "--dataset")?.context("--data-dir needs --dataset NAME")?;
        let name = name.to_str().context("invalid --dataset")?;
        ensure!(dir.is_dir(), "no such catalog {}", dir.display());
        if path != "log" && option(args, "--dry-run").is_none() {
            let (guard, _) = sparkles::Catalog::open_deferred(&dir, Default::default())?;
            catalog = Some(guard);
        }
        let db = sparkles::Catalog::inspect(dir)?
            .into_iter()
            .find(|d| d.name == name)
            .and_then(|d| d.path)
            .context("no such persistent dataset")?;
        args.extend(["--store".into(), db.into_os_string()]);
    }
    let remote = !local
        && (option(args, "--server").is_some() || std::env::var_os("SPARKLES_SERVER").is_some());
    if remote
        && (everyday
            || path.starts_with("graph ")
            || path.starts_with("branch ")
            || path.starts_with("config "))
        && option(args, "--dataset").is_none()
        && option(args, "--scope").is_none()
        && let Some(dataset) = std::env::var_os("SPARKLES_DATASET")
    {
        args.extend(["--dataset".into(), dataset]);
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
    match path {
        "dump" if option(args, "--output-dir").is_some() => {
            *handler = "backup";
            if let Some(format) = take(args, "--format")? {
                ensure!(format == "nq", "--output-dir requires N-Quads");
            }
            let dir = take(args, "--output-dir")?.unwrap();
            args.extend(["--out".into(), dir]);
        }
        "tools convert" if option(args, "--input-format").is_some() => {
            let format = take(args, "--input-format")?.unwrap();
            ensure!(format == "csv" || format == "tsv", "expected csv or tsv");
            *handler = "csv convert";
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
        "dataset clone" if store => *handler = "clone",
        "dataset clone" => {
            let name = take(args, "--dataset")?.context("dataset clone needs --dataset NAME")?;
            let to = take(args, "--to")?.context("dataset clone needs --to NAME")?;
            args.extend([name, to]);
        }
        "config check" if args.first().is_some_and(|v| v == "fuseki") => {
            return Err(clap::Error::raw(
                ErrorKind::InvalidSubcommand,
                "use sparkles config import fuseki FILE --check\n",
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
                return Err(clap::Error::raw(
                    ErrorKind::MissingRequiredArgument,
                    "config import fuseki requires --check\n",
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
                return Err(clap::Error::raw(
                    ErrorKind::MissingRequiredArgument,
                    "use --dataset NAME or --scope server\n",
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
    let action = path.split_whitespace().last().unwrap_or_default();
    let destructive = matches!(
        action,
        "delete"
            | "drop"
            | "remove"
            | "restore"
            | "restore-server"
            | "reseed"
            | "gc"
            | "revoke"
            | "clear"
            | "break-lock"
    ) || option(args, "--overwrite").is_some();
    // Memory forget owns its confirmation so it can list the affected graphs.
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
    }
    Ok(())
}

fn flags(path: &str, handler: &str, args: &mut Args, cmd: &Command) -> Result<()> {
    let supports = |flag| cmd.get_arguments().any(|a| a.get_long() == Some(flag));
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
            "--definition" if handler == "queries put" => "--json",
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
    let mut public = surface::command(false);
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
                        | "--store"
                        | "--dataset"
                        | "--server"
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
                        && (a.is_global_set() || flag == "format")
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
        let term = args.get(first).and_then(|s| s.to_str()).unwrap_or_default();
        let hint = super::routes::HINTS
            .iter()
            .find(|(old, _)| *old == term)
            .map_or("", |(_, hint)| *hint);
        report::usage(clap::Error::raw(
            ErrorKind::InvalidSubcommand,
            format!("unknown or incomplete command {term:?}. {hint}\nRun sparkles help --all.\n"),
        ))
    };
    let mut tail = inherited;
    tail.extend(args.split_off(end));
    args.truncate(first);
    let non_interactive = option(&args, "--non-interactive").is_some()
        || option(&tail, "--non-interactive").is_some();
    if tail.iter().take_while(|a| *a != "--").any(|a| {
        matches!(
            a.to_str().and_then(|s| s.split('=').next()),
            Some("--loc" | "--data" | "--results" | "--json" | "--out" | "--global")
        )
    }) {
        return Err(clap::Error::raw(
            ErrorKind::UnknownArgument,
            format!("retired option, see sparkles help {path}\n"),
        )
        .into());
    }
    ensure!(
        super::routes::MUTATIONS.contains(&path.as_str()) || option(&tail, "--yes").is_none(),
        "--yes is only valid for mutations"
    );
    let operands = tail
        .iter()
        .position(|v| v == "--")
        .map(|i| tail.split_off(i))
        .unwrap_or_default();
    let catalog_target = cmd.get_arguments().any(|a| a.get_id() == "catalog-dir");
    let catalog = resolve(&path, catalog_target, &mut handler, &mut tail)?;
    let mut typed = Cli::command();
    typed.build();
    let leaf = handler
        .split_whitespace()
        .try_fold(&typed, |c, w| c.find_subcommand(w))
        .context("command unavailable in this build")?;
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
    let matches = typed.try_get_matches_from_mut(args)?;
    Ok((typed, matches, catalog))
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
                ] {
                    assert!(parse_line(line).is_err(), "{line}");
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }
}

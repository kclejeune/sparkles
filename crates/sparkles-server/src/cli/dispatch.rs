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
    ensure!(i + 1 < args.len(), "missing value after {flag}");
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
    if everyday {
        ensure!(
            [store, dir, input, endpoint, has("--server")]
                .into_iter()
                .filter(|b| *b)
                .count()
                <= 1
                && !(has("--dataset") && (store || input || endpoint)),
            "multiple targets selected, choose one target mode"
        );
        if dir {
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
        "config import fuseki" => {
            ensure!(
                option(args, "--check").is_some(),
                "config import fuseki requires --check"
            );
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
            } else {
                ensure!(
                    path == "config diff",
                    "use --dataset NAME or --scope server"
                );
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
            | "forget"
            | "clear"
            | "break-lock"
    ) || option(args, "--overwrite").is_some();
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
    } else if (handler.starts_with("settings ")
        || supports("json") && !supports("format") && !supports("results"))
        && let Some(format) = take(args, "--format")?
    {
        ensure!(format == "json", "expected --format json");
        args.push("--json".into());
    }
    for arg in args.iter_mut().take_while(|a| *a != "--") {
        let Some(word) = arg.to_str() else { continue };
        let new = match word {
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
                )
            {
                return vec![OsString::from(key), OsString::from(value)];
            }
            vec![arg]
        })
        .collect();
    let first = root_index(&public, &args);
    let at = |n: usize| args.get(first + n).and_then(|s| s.to_str());
    if at(0) == Some("help") && at(1) == Some("--search") {
        let term = at(2).context("help --search needs a term")?;
        for line in surface::search(term) {
            println!("{line}");
        }
        std::process::exit(0);
    }
    if at(0) == Some("help") && at(1) == Some("--all") {
        if option(&args, "--format").is_some() {
            super::discovery::run(false)?;
        } else {
            for (path, _, _) in ROUTES {
                if path
                    .split_whitespace()
                    .try_fold(&public, |c, w| c.find_subcommand(w))
                    .is_some()
                {
                    println!("{path}");
                }
            }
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
    while let Some(next) = args
        .get(end)
        .and_then(|s| s.to_str())
        .and_then(|s| cmd.find_subcommand(s))
    {
        cmd = next;
        end += 1;
        if !cmd.has_subcommands() {
            break;
        }
    }
    let path = args[first..end]
        .iter()
        .filter_map(|s| s.to_str())
        .collect::<Vec<_>>()
        .join(" ");
    let Some(&(_, mut handler, _)) = ROUTES.iter().find(|(p, _, _)| *p == path) else {
        let term = at(0).unwrap_or_default();
        let hint = surface::search(term).next().unwrap_or_default();
        report::usage(clap::Error::raw(
            ErrorKind::InvalidSubcommand,
            format!("unknown or incomplete command {term:?}. {hint}\nRun sparkles help --all.\n"),
        ))
    };
    let mut tail = args.split_off(end);
    args.truncate(first);
    let non_interactive = option(&args, "--non-interactive").is_some()
        || option(&tail, "--non-interactive").is_some();
    ensure!(
        !tail.iter().take_while(|a| *a != "--").any(|a| matches!(
            a.to_str().and_then(|s| s.split('=').next()),
            Some("--loc" | "--data" | "--results" | "--json" | "--out")
        )),
        "retired option, see sparkles help {path}"
    );
    ensure!(
        super::routes::MUTATIONS.contains(&path.as_str()) || option(&tail, "--yes").is_none(),
        "--yes is only valid for mutations"
    );
    let catalog = resolve(&path, &mut handler, &mut tail)?;
    let mut typed = Cli::command();
    let leaf = handler
        .split_whitespace()
        .try_fold(&typed, |c, w| c.find_subcommand(w))
        .context("command unavailable in this build")?;
    controls(&path, handler, &mut tail, leaf, non_interactive)?;
    flags(&path, handler, &mut tail, leaf)?;
    args.extend(
        handler
            .split_whitespace()
            .map(OsStr::new)
            .map(OsString::from),
    );
    args.extend(tail);
    let matches = typed
        .try_get_matches_from_mut(args)
        .unwrap_or_else(|e| report::usage(e));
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

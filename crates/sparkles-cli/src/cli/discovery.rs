//! Command discovery walks the same feature-filtered clap tree as help and completions.
//! Never export defaults or environment values, which may contain credentials.
use super::report;
use anyhow::Result;
use clap::{ArgMatches, Command, error::ErrorKind};
use serde_json::json;
use std::io::{IsTerminal, Write};

#[derive(Clone, Copy)]
pub(super) enum Prompt {
    Editor,
    Login,
    Secret,
    Basic,
    Confirm,
    GraphRag,
}

pub(super) fn prompt(path: &[&str]) -> Option<Prompt> {
    match path {
        ["settings" | "config", "edit"] => Some(Prompt::Editor),
        ["auth", "login"] => Some(Prompt::Login),
        ["auth", "hash"]
        | ["auth", "config", "hash"]
        | ["server", "secrets", "set"]
        | ["secrets", "set"] => Some(Prompt::Secret),
        ["rsparql" | "rupdate"] => Some(Prompt::Basic),
        ["ai", "memory", "forget"] | ["memory", "forget"] => Some(Prompt::Confirm),
        ["ai", "graphrag", "build" | "refresh"] | ["graphrag", "build" | "refresh"] => {
            Some(Prompt::GraphRag)
        }
        _ => None,
    }
}

impl Prompt {
    pub(super) fn help(self) -> &'static str {
        match self {
            Self::Editor => {
                "--non-interactive refuses to launch an editor. Use config set or apply."
            }
            Self::Login => "--non-interactive requires an existing token with --token.",
            Self::Secret => "--non-interactive requires redirected standard input.",
            Self::Basic => "--non-interactive refuses --user without a password.",
            Self::Confirm => "--non-interactive requires --yes.",
            Self::GraphRag => "--non-interactive requires --confirm or --no-wait.",
        }
    }

    fn refuses(self, args: &ArgMatches, terminal: bool) -> bool {
        match self {
            Self::Editor => true,
            Self::Login => !args.contains_id("token"),
            Self::Secret => terminal,
            Self::Basic => args
                .get_one::<String>("user")
                .is_some_and(|u| !u.contains(':')),
            Self::Confirm => !args.get_flag("yes"),
            Self::GraphRag => !args.get_flag("confirm") && !args.get_flag("no_wait"),
        }
    }
}

pub(super) fn check(root: &ArgMatches) -> clap::error::Result<()> {
    if !root.get_flag("non_interactive") {
        return Ok(());
    }
    let mut path = Vec::new();
    let mut args = root;
    while let Some((name, sub)) = args.subcommand() {
        path.push(name);
        args = sub;
    }
    if let Some(rule) = prompt(&path)
        && rule.refuses(args, std::io::stdin().is_terminal())
    {
        return Err(clap::Error::raw(ErrorKind::ArgumentConflict, rule.help()));
    }
    Ok(())
}

// Some feature-disabled builds retain parsers for compatibility diagnostics.
pub(super) fn available(path: &[&str]) -> bool {
    match path {
        ["index", "geo", ..] => cfg!(feature = "geo"),
        ["index", "text", ..] => cfg!(feature = "text"),
        ["shacl", ..] => cfg!(feature = "shacl"),
        ["shex", ..] => cfg!(feature = "shex"),
        ["infer", ..] => cfg!(feature = "reasoning"),
        _ => true,
    }
}

fn cmd_profile(cmd: &Command) -> Option<&'static str> {
    cmd.get_arguments()
        .any(|a| {
            a.get_id() == "instance-profile"
                || (cmd.get_name() == "ui" && a.get_long() == Some("profile"))
        })
        .then_some("--profile NAME")
}

fn walk<'a>(
    cmd: &'a Command,
    path: &mut Vec<&'a str>,
    out: &mut impl Write,
    lines: bool,
    first: &mut bool,
) -> Result<()> {
    for child in cmd
        .get_subcommands()
        .filter(|c| c.get_name() != "help" && !c.is_hide_set())
    {
        path.push(child.get_name());
        let aliases: Vec<_> = child.get_visible_aliases().collect();
        let flags: Vec<_> = child
            .get_arguments()
            .filter(|a| !a.is_hide_set())
            .flat_map(|a| a.get_long_and_visible_aliases().unwrap_or_default())
            .collect();
        let experimental = super::routes::ROUTES.iter().any(|(name, _, experimental)| {
            *experimental && name.split_whitespace().eq(path.iter().copied())
        });
        let mut item = json!({
            "experimental": experimental,
            "version": report::VERSION, "type": "command", "path": path,
            "aliases": aliases, "flags": flags, "available": available(path),
            "about": child.get_about().map(ToString::to_string),
            "nonInteractive": prompt(path).map(Prompt::help),
        });
        if (flags.contains(&"server") || cmd_profile(child).is_some())
            && path.first() != Some(&"instance")
        {
            item["instanceSelectors"] = json!({
                "beforeCommand": "--profile NAME",
                "afterCommand": cmd_profile(child),
                "remote": flags.contains(&"server").then_some("--server @NAME"),
            });
        }
        if lines {
            report::line(out, &item)?;
        } else {
            if !*first {
                write!(out, ",")?;
            }
            serde_json::to_writer(&mut *out, &item)?;
            *first = false;
        }
        walk(child, path, out, lines, first)?;
        path.pop();
    }
    Ok(())
}

pub(super) fn run(lines: bool) -> Result<()> {
    let command = super::surface::command(false);
    report::read_stdout(|out| {
        if !lines {
            write!(out, r#"{{"version":{},"commands":["#, report::VERSION)?;
        }
        walk(&command, &mut vec![], out, lines, &mut true)?;
        let exits = json!({
            "success": 0, "failure": 1, "usage": 2, "guardRefusal": report::REFUSED,
            "partial": report::PARTIAL
        });
        if lines {
            report::line(
                out,
                &json!({"version": report::VERSION, "type": "summary", "exitCodes": exits}),
            )?;
        } else {
            writeln!(out, r#"],"exitCodes":{exits}}}"#)?;
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_prompts_accept_pipes_only() {
        let args = ArgMatches::default();
        assert!(Prompt::Secret.refuses(&args, true));
        assert!(!Prompt::Secret.refuses(&args, false));
    }

    #[test]
    fn command_paths_share_their_prompt_policy_with_help() {
        let cmd = std::thread::Builder::new()
            .stack_size(crate::THREAD_STACK)
            .spawn(super::super::command)
            .unwrap()
            .join()
            .unwrap();
        for path in [
            &["config", "edit"][..],
            &["server", "secrets", "set"],
            #[cfg(feature = "auth")]
            &["auth", "login"],
            #[cfg(feature = "memory")]
            &["ai", "memory", "forget"],
            #[cfg(feature = "memory")]
            &["ai", "graphrag", "build"],
            #[cfg(feature = "memory")]
            &["ai", "graphrag", "refresh"],
        ] {
            let child = path.iter().fold(&cmd, |c, n| c.find_subcommand(n).unwrap());
            assert_eq!(
                child.get_after_help().unwrap().to_string(),
                prompt(path).unwrap().help()
            );
        }
    }
}

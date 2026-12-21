//! `sparkles completions` and `sparkles man`: shell completion scripts and man pages,
//! generated from the clap definition of the CLI.

use anyhow::{Context, Result};
use clap::Command;
use std::fmt::Write as _;
use std::io::Write;
use std::path::PathBuf;

const COMMAND_GROUPS: &[(&str, &[&str])] = &[
    (
        "Server and SPARQL",
        &[
            "serve", "ping", "query", "update", "queries", "views", "graphql",
        ],
    ),
    (
        "Load and export data",
        &["load", "dump", "export", "patch", "csv", "map"],
    ),
    (
        "Datasets and history",
        &[
            "dataset",
            "branch",
            "snapshot",
            "log",
            "diff",
            "history",
            "merge",
            "revert",
            "cherry-pick",
            "clone",
            "git",
        ],
    ),
    (
        "Search, reasoning, and validation",
        &[
            "index",
            "text-index",
            "text-dict",
            "geo-index",
            "vector",
            "schema",
            "reason",
            "infer",
            "ontology",
            "shacl",
            "shex",
            "algo",
        ],
    ),
    (
        "Administration and maintenance",
        &[
            "auth",
            "settings",
            "secrets",
            "validation",
            "quota",
            "compaction",
            "describe-settings",
            "notify",
            "backup",
            "repo",
            "replication",
            "config",
            "check",
            "stats",
            "compact",
            "migrate",
            "vocab-index",
        ],
    ),
    (
        "Documents, models, and agents",
        &[
            "source", "ingest", "models", "ask", "memory", "graphrag", "mcp",
        ],
    ),
    (
        "RDF, SPARQL, and developer tools",
        &[
            "convert",
            "compare",
            "qparse",
            "uparse",
            "rsparql",
            "rupdate",
            "rset",
            "rdfpatch",
            "iri",
            "langtag",
            "fmt",
            "lint",
            "lsp",
            "openapi",
            "version",
            "completions",
            "man",
        ],
    ),
];

/// Change the root help layout without changing the command tree.
pub(crate) fn group_root_help(cmd: Command) -> Command {
    const EXAMPLES: &str = "Start a server or load and query a local Turtle file:\n  \
        sparkles serve --mem demo\n  \
        sparkles load --create --loc ./db data.ttl\n  \
        sparkles query --loc ./db 'SELECT * WHERE { ?s ?p ?o } LIMIT 10'\n\n";

    let mut help = String::from(EXAMPLES);
    for (heading, names) in COMMAND_GROUPS {
        let commands = names.iter().filter_map(|name| cmd.find_subcommand(name));
        write_group(&mut help, heading, commands);
        if *heading == "Datasets and history" {
            help.push_str(
                "  Use log for commits, diff for state differences, and history for changes.\n\n",
            );
        }
    }
    // Keep newly added commands discoverable while their group is being assigned.
    let ungrouped = cmd.get_subcommands().filter(|command| {
        !COMMAND_GROUPS
            .iter()
            .any(|(_, names)| names.contains(&command.get_name()))
    });
    write_group(&mut help, "Other commands", ungrouped);
    help.push_str(
        "Run 'sparkles help COMMAND' for command options. The store and engine options\n\
         are listed by the commands that open a database or run a server.",
    );

    cmd.before_help(help).help_template(
        "{about-with-newline}\n{usage-heading} {usage}\n\n{before-help}Options:\n{options}\n",
    )
}

fn write_group<'a>(help: &mut String, heading: &str, commands: impl Iterator<Item = &'a Command>) {
    let mut commands = commands.filter(|command| !command.is_hide_set()).peekable();
    if commands.peek().is_none() {
        return;
    }
    writeln!(help, "{heading}:").unwrap();
    let mut column = 0;
    for (index, command) in commands.enumerate() {
        let name = command.get_name();
        let aliases: Vec<_> = command.get_visible_aliases().collect();
        let label = if aliases.is_empty() {
            std::borrow::Cow::Borrowed(name)
        } else {
            format!("{name} ({})", aliases.join(", ")).into()
        };
        if index != 0 {
            if column + 2 + label.len() > 79 {
                help.push_str(",\n");
                column = 0;
            } else {
                help.push_str(", ");
                column += 2;
            }
        }
        if column == 0 {
            help.push_str("  ");
            column = 2;
        }
        help.push_str(&label);
        column += label.len();
    }
    help.push_str("\n\n");
}

#[derive(clap::Args)]
pub struct CompletionsArgs {
    /// The shell: bash, zsh, fish, elvish or powershell
    #[arg(value_enum)]
    shell: clap_complete::Shell,
}

#[derive(clap::Args)]
pub struct ManArgs {
    /// Write sparkles.1 and one page per subcommand (sparkles-serve.1, …) into this
    /// directory, creating it if needed; without it, print sparkles.1 on stdout
    #[arg(long, value_name = "DIR")]
    dir: Option<PathBuf>,
}

/// Print the completion script for `args.shell` on stdout.
pub fn completions(args: CompletionsArgs, mut cmd: Command) -> Result<()> {
    let name = cmd.get_name().to_string();
    let mut out = Vec::new();
    clap_complete::generate(args.shell, &mut cmd, name, &mut out);
    write_stdout(&out)
}

/// Write the man pages.
pub fn man(args: ManArgs, cmd: Command) -> Result<()> {
    match args.dir {
        Some(dir) => {
            std::fs::create_dir_all(&dir)
                .with_context(|| format!("cannot create {}", dir.display()))?;
            clap_mangen::generate_to(cmd, &dir)
                .with_context(|| format!("cannot write man pages to {}", dir.display()))?;
        }
        None => {
            let mut out = Vec::new();
            clap_mangen::Man::new(cmd.disable_help_subcommand(true)).render(&mut out)?;
            write_stdout(&out)?;
        }
    }
    Ok(())
}

/// Write `bytes` to stdout. A closed pipe (`sparkles completions zsh | head`) is not an
/// error.
pub fn write_stdout(bytes: &[u8]) -> Result<()> {
    let mut out = std::io::stdout().lock();
    match out.write_all(bytes).and_then(|()| out.flush()) {
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        r => Ok(r?),
    }
}

#[cfg(test)]
pub(crate) mod compatibility;

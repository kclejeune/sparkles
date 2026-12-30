//! Validate and inspect the serve plan, or import an Apache Jena Fuseki deployment.
use super::serve::{ServeArgs, plan};
use crate::fuseki_config::{self, UserSource};
use anyhow::Result;
use clap::{Args, Subcommand, ValueEnum};
use sparkles_runtime::config::layout::{Layout, Roots};
use std::path::PathBuf;

#[derive(Args)]
pub struct ConfigArgs {
    #[command(subcommand)]
    cmd: ConfigCmd,
}

/// The servers whose configurations convert.
#[derive(Clone, Copy, ValueEnum)]
enum Source {
    /// Apache Jena Fuseki: config.ttl, the service files of run/configuration/, and
    /// shiro.ini or the password file of fuseki:passwd
    Fuseki,
}

#[derive(Subcommand)]
enum ConfigCmd {
    /// List the installed commands, aliases, flags, noninteractive requirements and exit codes
    Commands {
        #[arg(long, default_value = "json", value_parser = ["json", "jsonl"])]
        format: String,
    },
    /// Convert another server's configuration into a `serve` script, settings files and
    /// an auth configuration, and report what was converted, approximated or
    /// unsupported (exit status 1 when something important could not be converted, 2
    /// on an error)
    Import {
        /// The kind of configuration to read
        #[arg(value_enum)]
        source: Source,
        /// Fuseki configuration files (config.ttl and service files), or Fuseki base
        /// directories holding config.ttl, configuration/ and shiro.ini
        #[arg(required = true, value_name = "PATH")]
        inputs: Vec<PathBuf>,
        #[command(flatten)]
        input: Input,
        /// Directory to write serve.sh, load.sh, auth.toml, the dataset settings and
        /// report.txt into
        #[arg(long, default_value = "sparkles-config")]
        out: PathBuf,
        /// Only print the report: write nothing and hash no password
        #[arg(long)]
        check: bool,
        /// Write into --out even when it is not empty
        #[arg(long)]
        force: bool,
    },
    /// Validate the configuration, or report what an import would convert.
    Check {
        #[arg(value_enum, requires = "inputs")]
        source: Option<Source>,
        /// Fuseki configuration files (config.ttl and service files), or Fuseki base
        /// directories holding config.ttl, configuration/ and shiro.ini
        #[arg(requires = "source", value_name = "PATH")]
        inputs: Vec<PathBuf>,
        #[command(flatten)]
        input: Input,
        /// Validate local files and source directories (the default).
        #[arg(long, conflicts_with_all = ["source", "no_preflight"])]
        preflight: bool,
        /// Skip filesystem checks outside the configuration documents.
        #[arg(long, conflicts_with = "source")]
        no_preflight: bool,
        #[command(flatten)]
        serve: Box<ServeArgs>,
    },
    /// Print the resolved configuration with the source of each field.
    Show {
        #[arg(long, required = true)]
        effective: bool,
        #[command(flatten)]
        serve: Box<ServeArgs>,
    },
    /// Print the JSON Schema for this build.
    Schema,
}

/// The configuration, its users and the report format.
#[derive(Args)]
struct Input {
    /// Shiro's shiro.ini with the users and URL rules (default: a shiro.ini next to the
    /// configuration)
    #[arg(long, value_name = "FILE", conflicts_with = "passwd")]
    shiro: Option<PathBuf>,
    /// The password file of fuseki:passwd (default: the file the configuration names)
    #[arg(long, value_name = "FILE")]
    passwd: Option<PathBuf>,
    /// Report format: text or json
    #[arg(long, default_value = "text", value_parser = ["text", "json"])]
    format: String,
}

/// Run before telemetry or store setup, just like serve --dry-run.
pub(crate) fn inspect(mut cli: crate::Cli, m: &clap::ArgMatches) -> Result<()> {
    let crate::Cmd::Config(args) = cli.cmd else {
        unreachable!()
    };
    let (serve, no_preflight, show) = match args.cmd {
        ConfigCmd::Schema => {
            println!("{}", serde_json::to_string_pretty(&plan::schema())?);
            return Ok(());
        }
        ConfigCmd::Check {
            source: None,
            serve,
            no_preflight,
            ..
        } => (serve, no_preflight, false),
        ConfigCmd::Show { serve, .. } => (serve, false, true),
        _ => return run(args),
    };
    let mut serve = serve;
    let mut fallback = Layout::Native;
    if serve.config.is_empty() && std::env::var_os("SPARKLES_DEPLOYMENT").is_none() {
        let roots = Roots::discover(Vec::new())?;
        serve.config = roots.paths;
        fallback = roots.layout;
    }
    cli.cmd = crate::Cmd::Serve(serve);
    let output = plan::compile(&mut cli, m, no_preflight, false)?;
    if show {
        println!(
            "{}",
            serde_json::to_string_pretty(&plan::effective(output, fallback)?)?
        );
    }
    Ok(())
}

fn run(args: ConfigArgs) -> Result<()> {
    let (source, inputs, input, out) = match args.cmd {
        ConfigCmd::Commands { format } => return crate::cli::discovery::run(format == "jsonl"),
        ConfigCmd::Import {
            source,
            inputs,
            input,
            out,
            check,
            force,
        } => (source, inputs, input, (!check).then_some((out, force))),
        ConfigCmd::Check {
            source: Some(source),
            inputs,
            input,
            ..
        } => (source, inputs, input, None),
        _ => unreachable!(),
    };
    match source {
        Source::Fuseki => fuseki_config::import(
            &inputs,
            &UserSource {
                shiro: input.shiro,
                passwd: input.passwd,
            },
            out.as_ref().map(|(dir, force)| (dir.as_path(), *force)),
            input.format == "json",
        ),
    }
}

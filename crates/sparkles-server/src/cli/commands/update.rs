//! The local and remote targets of `sparkles update`.

use crate::cli::target as cli_target;
use crate::cli::target::{Selectors, Target};
use anyhow::{Result, bail};
use clap::Args as ClapArgs;
use sparkles::preview::{self, DryRun, MAX_LISTED_CHANGES, Outcome, Preview};
use sparkles::sparql::QueryOptions;
use sparkles::store::StoreOptions;
use std::ffi::OsString;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(ClapArgs)]
pub(crate) struct Args {
    /// Local database directory
    #[arg(long)]
    loc: Option<PathBuf>,
    #[arg(long, visible_alias = "file", conflicts_with = "text")]
    update: Option<PathBuf>,
    text: Option<String>,
    /// One self-contained SPARQL operation. Repeat to commit the batch atomically (1 MiB total).
    #[arg(long, conflicts_with_all = ["text", "update"])]
    statement: Vec<String>,
    /// A message recorded with the commit (shown by `log` and in /$/commits)
    #[arg(long)]
    message: Option<String>,
    /// A server to send this to instead of a local database (with --dataset).
    /// Defaults to SPARKLES_SERVER when --loc is absent.
    #[arg(long)]
    server: Option<String>,
    /// The dataset on --server
    #[arg(long)]
    dataset: Option<String>,
    /// Allow plain http to a --server other than localhost
    #[arg(long)]
    insecure_http: bool,
    /// Preview an update locally or on a server advertising update previews.
    /// Opening the database runs normal startup recovery and takes its writer lock.
    #[arg(long)]
    dry_run: bool,
    /// List up to N changed quads in the preview (0 through 10,000, default 0)
    #[arg(long, value_name = "N", requires = "dry_run", value_parser = clap::value_parser!(u32).range(..=MAX_LISTED_CHANGES as i64))]
    changes: Option<u32>,
    /// Output the preview as JSON instead of the human-readable report
    #[arg(long, requires = "dry_run", value_parser = ["json"])]
    format: Option<String>,
    // where SERVICE and LOAD may connect in a local run (a --server applies its own)
    #[command(flatten)]
    outbound: crate::outbound::OutboundArgs,
}

fn batch(statements: &[String]) -> Result<String> {
    const MAX: usize = 1 << 20;
    let mut text = String::new();
    for (index, statement) in statements.iter().enumerate() {
        if text
            .len()
            .saturating_add(statement.len())
            .saturating_add(if index == 0 { 0 } else { 3 })
            > MAX
        {
            bail!("update batch exceeds {MAX} bytes");
        }
        let statement = statement.trim();
        let parsed = sparkles::sparql::update::parse_update(statement, &QueryOptions::default())?;
        if parsed.operations.len() != 1 {
            bail!(
                "--statement {} must contain exactly one operation",
                index + 1
            );
        }
        // A BASE would also change the meaning of later IRI() expressions.
        if parsed.base_iri.is_some() {
            bail!("BASE cannot be scoped to one --statement");
        }
        if index != 0 {
            text.push_str("\n;\n");
        }
        text.push_str(statement.strip_suffix(';').unwrap_or(statement));
    }
    // Reparse the exact wire text to catch boundaries involving comments,
    // conflicting prologues and blank node labels shared between operations.
    if sparkles::sparql::update::parse_update(&text, &QueryOptions::default())?
        .operations
        .len()
        != statements.len()
    {
        bail!("invalid statement boundary");
    }
    Ok(text)
}

impl Args {
    pub(crate) fn resolve(
        &self,
        branch: Option<&str>,
        commit_digests: bool,
    ) -> Result<Target<PathBuf>> {
        cli_target::exit_on_usage(self.resolve_with(branch, commit_digests, || {
            std::env::var_os("SPARKLES_SERVER")
        }))
    }

    fn resolve_with(
        &self,
        branch: Option<&str>,
        commit_digests: bool,
        ambient: impl FnOnce() -> Option<OsString>,
    ) -> Result<Target<PathBuf>> {
        Selectors {
            loc: self.loc.as_deref(),
            server: self.server.as_deref(),
            dataset: self.dataset.as_deref(),
            insecure_http: self.insecure_http,
        }
        .update(branch, self.dry_run, commit_digests, ambient)
    }

    pub(crate) fn run(
        self,
        target: Target<PathBuf>,
        opts: StoreOptions,
        no_validate: bool,
        aggregate_errors: Option<&str>,
    ) -> Result<ExitCode> {
        let update = match (self.update, self.text) {
            (Some(file), _) => crate::cli::common::read_text(&file)?,
            (None, Some(text)) => text,
            _ if !self.statement.is_empty() => batch(&self.statement)?,
            _ => bail!("no update given"),
        };
        let message = self
            .message
            .as_deref()
            .map(sparkles::annotations::validate_user_message)
            .transpose()?
            .flatten();
        let loc = match target {
            Target::Local(loc) => loc,
            #[cfg(feature = "auth")]
            Target::Remote(target) => {
                if no_validate {
                    bail!("--no-validate requires --loc");
                }
                if self.dry_run {
                    let ok = crate::remote::client::preview_update(
                        target,
                        &update,
                        message.as_deref(),
                        aggregate_errors,
                        self.changes.unwrap_or_default(),
                        self.format.is_some(),
                    )?;
                    return Ok(if ok {
                        ExitCode::SUCCESS
                    } else {
                        ExitCode::FAILURE
                    });
                }
                return crate::remote::client::update(
                    target.base,
                    &target.dataset,
                    &update,
                    message.as_deref(),
                    aggregate_errors,
                )
                .map(|()| ExitCode::SUCCESS);
            }
        };
        let outbound = self.outbound.local_policy()?;
        let store = if self.dry_run {
            crate::cli::common::open_local_write(opts, no_validate, |opts| {
                super::branch::open_existing_db(&loc, opts)
            })?
        } else {
            crate::cli::common::open_for_write(&loc, opts, no_validate)?
        };
        let changes = self.changes.unwrap_or_default() as usize;
        let qopts = QueryOptions {
            prefixes: store.prefixes().into_iter().collect(),
            allow_service: true,
            outbound,
            write: sparkles::guard::WriteOptions {
                message,
                dry_run: self.dry_run.then_some(DryRun {
                    changes,
                    ..Default::default()
                }),
                ..Default::default()
            },
            // the flag comes before the dataset's own setting, as for `query`
            aggregate_errors: aggregate_errors
                .map(|m| m.parse().expect("clap admits only the readings")),
            ..Default::default()
        };
        let result = sparkles::sparql::update::update(&store, &update, &qopts);
        if self.dry_run {
            let report = preview::catch(result)?;
            let mut out = io::stdout().lock();
            let branch = store.branch_name();
            if self.format.is_some() {
                let doc = crate::http::preview_json(
                    &loc.to_string_lossy(),
                    report.dataset_id,
                    &store,
                    &report,
                    changes,
                    false,
                );
                serde_json::to_writer(&mut out, &doc)?;
                writeln!(out)?;
            } else {
                write_preview(&mut out, &loc, &branch, &report)?;
            }
            out.flush()?;
            return Ok(match report.outcome() {
                Outcome::Commit | Outcome::NoChange => ExitCode::SUCCESS,
                Outcome::Rejected | Outcome::StorageRefused | Outcome::PreconditionFailed => {
                    ExitCode::FAILURE
                }
            });
        }
        let s = result?;
        let commit = match &s.commit {
            Some(r) if r.committed => format!("commit {}", r.commit.seq),
            Some(r) => format!("no change · head {}", r.commit.seq),
            None => String::new(),
        };
        eprintln!(
            "{} @ {} · inserted {} · deleted {} · {commit} · {:.2} ms{}",
            loc.display(),
            store.branch_name(),
            s.inserted,
            s.deleted,
            s.timing.total_ms,
            crate::cli::common::validation_note(
                s.commit.as_ref().and_then(|r| r.validation.as_deref()),
            )
        );
        Ok(ExitCode::SUCCESS)
    }
}

fn write_preview(out: &mut impl Write, loc: &Path, branch: &str, p: &Preview) -> io::Result<()> {
    writeln!(
        out,
        "Dry run for {} on {branch} · {} · no candidate changes published",
        loc.display(),
        p.outcome().name(),
    )?;
    writeln!(out, "Dataset {} · branch {}", p.dataset_id, p.branch_id)?;
    if let Some(commit) = &p.commit {
        writeln!(
            out,
            "Head {} · candidate commit {} · {} · {} quads after",
            p.head.seq,
            commit.seq,
            commit.kind.name(),
            commit.quads,
        )?;
        if let Some(message) = &p.message {
            writeln!(out, "Message {message}")?;
        }
    } else {
        writeln!(out, "Head {} · {} quads", p.head.seq, p.head.quads)?;
    }
    let inserted: u64 = p.graphs.iter().map(|g| g.inserted).sum();
    let deleted: u64 = p.graphs.iter().map(|g| g.deleted).sum();
    writeln!(out, "Inserted {inserted} · deleted {deleted}")?;
    for g in &p.graphs {
        let name = match &g.graph {
            oxrdf::GraphName::DefaultGraph => "default graph".to_owned(),
            name => name.to_string(),
        };
        writeln!(
            out,
            "  {name} · inserted {} · deleted {}",
            g.inserted, g.deleted
        )?;
    }
    if let Some(validation) = &p.validation {
        writeln!(
            out,
            "{} validation {} · {} blocking findings",
            validation.language.title(),
            validation.status.name(),
            validation.blocking,
        )?;
    }
    let storage = if p.storage.refused.is_some() {
        "refused"
    } else {
        "fits"
    };
    write!(out, "Storage {storage}")?;
    for (label, value) in [
        ("used", p.storage.used),
        ("projected", p.storage.projected),
        ("limit", p.storage.limit),
    ] {
        if let Some(value) = value {
            write!(out, " · {label} {value} bytes")?;
        }
    }
    writeln!(out)?;
    if let Some(error) = p.error() {
        writeln!(out, "{error}")?;
    }
    if let Some(total) = p.changes_total {
        writeln!(out, "Showing {} of {total} changes", p.changes.len())?;
        for (op, quad) in &p.changes {
            writeln!(out, "{} {quad}", op.sign())?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Cli, Cmd};
    use clap::{Parser, error::ErrorKind};

    fn with_cli_stack(f: impl FnOnce() + Send + 'static) {
        std::thread::Builder::new()
            .stack_size(crate::THREAD_STACK)
            .spawn(f)
            .unwrap()
            .join()
            .unwrap();
    }

    fn args(options: &[&str]) -> Args {
        let cli = Cli::try_parse_from(
            ["sparkles", "update"]
                .into_iter()
                .chain(options.iter().copied()),
        )
        .unwrap();
        let Cmd::Update(args) = cli.cmd else {
            unreachable!()
        };
        args
    }

    #[test]
    fn batch_bounds_the_complete_request_including_separators() {
        let mut operation = "CLEAR ALL #".to_owned();
        operation.push_str(&"x".repeat((1 << 20) - operation.len()));
        assert!(batch(std::slice::from_ref(&operation)).is_ok());
        assert!(
            batch(&[operation, "CLEAR ALL".into()])
                .unwrap_err()
                .to_string()
                .contains("exceeds")
        );
    }

    #[test]
    fn explicit_local_selection_skips_the_ambient_lookup() {
        with_cli_stack(|| {
            let args = args(&["--loc", "db"]);
            assert!(matches!(
                args.resolve_with(None, false, || panic!("ambient lookup")),
                Ok(Target::Local(path)) if path == std::path::Path::new("db")
            ));
        });
    }

    #[test]
    fn local_with_explicit_remote_intent_is_a_usage_error() {
        with_cli_stack(|| {
            for flags in [
                &["--server", "http://localhost"][..],
                &["--dataset", "ds"],
                &["--insecure-http"],
            ] {
                let options = [&["--loc", "db"][..], flags].concat();
                let error = args(&options)
                    .resolve_with(None, false, || panic!("ambient lookup"))
                    .err()
                    .unwrap();
                assert_eq!(
                    error.downcast::<clap::Error>().unwrap().kind(),
                    ErrorKind::ArgumentConflict
                );
            }
        });
    }

    #[test]
    fn no_target_does_not_select_a_saved_server() {
        with_cli_stack(|| {
            let error = args(&[]).resolve_with(None, false, || None).err().unwrap();
            assert_eq!(
                error.downcast::<clap::Error>().unwrap().kind(),
                ErrorKind::MissingRequiredArgument
            );
        });
    }
}

//! The local and remote targets of `sparkles update`.

#[cfg(feature = "auth")]
#[path = "update/preview.rs"]
mod remote_preview;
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
    /// Write a versioned local receipt to stdout for each completed write
    #[arg(long, requires = "loc", conflicts_with = "dry_run", value_parser = ["json", "jsonl"])]
    receipt: Option<String>,
    /// Create the local database if it is missing (main branch only).
    #[arg(long, requires = "loc", conflicts_with = "dry_run")]
    create: bool,
    #[arg(long, visible_alias = "file", conflicts_with = "text")]
    update: Option<PathBuf>,
    text: Option<String>,
    /// One self-contained SPARQL operation. Repeat to commit the batch atomically (1 MiB total).
    #[arg(long, conflicts_with_all = ["text", "update"])]
    statement: Vec<String>,
    /// A message recorded with the commit (shown by `log` and in /api/v1/datasets/{ds}/commits)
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
    /// Output the write receipt or preview as JSON
    #[arg(long, conflicts_with="receipt", value_parser = ["json"])]
    format: Option<String>,
    // where SERVICE and LOAD may connect in a local run (a --server applies its own)
    #[command(flatten)]
    outbound: crate::outbound::OutboundArgs,
}

// Every braced operation lowers to one algebra operation and ends at a '}'.
// The only operations that can disappear after it are identity transfers.
// These have no braces, so any later '}' must be in a comment.
fn braced_end(text: &str, start: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut lo = start;
    let mut hi = bytes.len();
    let mut end = None;
    // A prefix just before the closing brace still needs that brace. A
    // prefix ending inside a trailing comment already parses. Bisect so a
    // comment full of braces cannot force a parse per brace.
    while lo < hi {
        // Normally the last brace is the end. Only bisect on a trailing comment.
        let mid = if hi == bytes.len() {
            hi
        } else {
            lo + (hi - lo).div_ceil(2)
        };
        if let Some(offset) = bytes[lo..mid].iter().rposition(|&c| c == b'}') {
            let i = lo + offset;
            let prefix = &text[..i];
            if prefix.rsplit(['\r', '\n']).next()?.contains('#')
                && sparkles::sparql::update::parse_update(prefix, &QueryOptions::default()).is_ok()
            {
                hi = i;
                continue;
            }
            end = Some(i + 1);
        }
        lo = mid;
    }
    end
}

// MOVE and COPY expand and identity transfers disappear in the algebra.
// Scan only the prologue and graph commands of an already valid update.
// Leave everything inside templates, data and WHERE groups to the parser.
fn single_statement(text: &str, operations: usize) -> Option<&str> {
    if !text.contains(';') {
        return Some(text);
    }
    let bytes = text.as_bytes();
    let mut i = 0;
    let mut complete = false;
    while let Some(&b) = bytes.get(i) {
        match b {
            b'#' => {
                while !matches!(bytes.get(i), None | Some(b'\n' | b'\r')) {
                    i += 1;
                }
                continue;
            }
            b' ' | b'\t' | b'\r' | b'\n' => {}
            b';' => {
                let trailing = text[i + 1..].split(['\n', '\r']).all(|line| {
                    let line = line.trim_start();
                    line.is_empty() || line.starts_with('#')
                });
                return trailing.then_some(&text[..i]);
            }
            _ if complete => return None,
            b'\\' => i += 1,
            // VERSION takes a short string.
            b'\'' | b'"' => {
                i += 1;
                while *bytes.get(i)? != b {
                    i += if bytes[i] == b'\\' { 2 } else { 1 };
                }
            }
            // Comparisons and triple terms only occur inside groups.
            b'<' => i += text[i..].find('>')?,
            b'{' => {
                if operations != 1 {
                    return None;
                }
                i = braced_end(text, i)?;
                complete = true;
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    Some(text)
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
        let statement = single_statement(statement, parsed.operations.len()).ok_or_else(|| {
            anyhow::anyhow!(
                "--statement {} must contain exactly one operation",
                index + 1
            )
        })?;
        // A prologue alone accepts another operation without a separator.
        // A real identity transfer does not, even though its algebra is empty.
        if parsed.operations.is_empty()
            && sparkles::sparql::update::parse_update(
                &format!("{statement}\nCLEAR ALL"),
                &QueryOptions::default(),
            )
            .is_ok()
        {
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
        text.push_str(statement);
    }
    // Reparse the exact wire text to catch boundaries involving comments,
    // conflicting prologues and blank node labels shared between operations.
    sparkles::sparql::update::parse_update(&text, &QueryOptions::default())?;
    Ok(text)
}

#[cfg(feature = "auth")]
fn remote_update(
    target: crate::remote::RemoteTarget,
    update: &str,
    message: Option<&str>,
    aggregate: Option<&str>,
    receipt: bool,
) -> Result<ExitCode> {
    use crate::remote::{JsonBody, Remote};
    use anyhow::Context;
    let remote = Remote::open_base(target.base)?;
    let (name, branch) = target
        .dataset
        .split_once('@')
        .unwrap_or((&target.dataset, "main"));
    let mut params = form_urlencoded::Serializer::new(String::new());
    if branch != "main" {
        params.append_pair("branch", branch);
    }
    if let Some(mode) = aggregate {
        params.append_pair("aggregate-errors", mode);
    }
    if receipt {
        params.append_pair("receipt", "true");
    }
    let mut path = format!(
        "/api/v1/datasets/{}/update",
        crate::cli::common::percent_encode(name)
    );
    let query = params.finish();
    if !query.is_empty() {
        path.push('?');
        path.push_str(&query);
    }
    let mut request = remote
        .req(reqwest::Method::POST, &path)
        .header("content-type", "application/sparql-update")
        .header("accept", "application/json");
    if let Some(m) = message {
        request = request.header(
            "sparkles-commit-message",
            crate::remote::client::message_header(m),
        );
    }
    let response = request
        .body(update.to_owned())
        .send()
        .context("receipt unknown, check the commit log before retrying")?;
    let response = remote.check(Ok(response), Some(name))?;
    if receipt {
        let doc = response
            .json_value()
            .context("receipt unknown, the server returned no receipt")?;
        let value = doc.get("receipt").unwrap_or(&doc);
        let committed = value["committed"]
            .as_bool()
            .context("receipt unknown, missing committed field")?;
        crate::cli::report::write_receipt(
            &format!("{}/{name}", remote.base),
            branch,
            "update",
            value,
            committed,
            false,
        )?;
    } else {
        eprintln!("{} /{name} @ {branch}", remote.base);
        println!("{}", response.text()?);
    }
    Ok(ExitCode::SUCCESS)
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
                    let ok = remote_preview::preview_update(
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
                return remote_update(
                    target,
                    &update,
                    message.as_deref(),
                    aggregate_errors,
                    self.format.is_some(),
                );
            }
        };
        let outbound = self.outbound.local_policy()?;
        // Clap excludes --create from previews.
        let store = crate::cli::common::open_for_write(&loc, opts, no_validate, self.create)?;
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
                let mut doc = crate::http::preview_json(
                    &loc.to_string_lossy(),
                    report.dataset_id,
                    &store,
                    &report,
                    changes,
                    false,
                );
                doc["version"] = crate::cli::report::VERSION.into();
                doc["command"] = "update".into();
                doc["status"] = "preview".into();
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
        if self.receipt.is_some() || self.format.is_some() {
            let receipt = s
                .commit
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("update returned no receipt"))?;
            crate::cli::report::receipt(&loc, &store.branch_name(), "update", receipt, false)?;
        }
        if self.format.is_some() {
            return Ok(ExitCode::SUCCESS);
        }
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

pub(super) fn local_preview(
    command: &str,
    loc: &Path,
    store: &sparkles::store::Store,
    preview: &Preview,
) -> Result<()> {
    let mut doc = crate::http::preview_json(
        &loc.to_string_lossy(),
        preview.dataset_id,
        store,
        preview,
        0,
        false,
    );
    print_preview(command, &mut doc)
}

/// Print a C15 preview document as one line of JSON. A refused write fails the command
/// after its preview is printed, whether the preview ran here or on a server.
pub(super) fn print_preview(command: &str, doc: &mut serde_json::Value) -> Result<()> {
    crate::cli::report::envelope(doc, command, "preview");
    println!("{}", serde_json::to_string(doc)?);
    match doc["outcome"].as_str() {
        Some("commit" | "no-change") => Ok(()),
        outcome => bail!("preview outcome: {}", outcome.unwrap_or("unknown")),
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
    fn batch_counts_source_statements_before_lowering() {
        let operations = [
            r"MOVE DEFAULT TO GRAPH <urn:\u0061;#b>; # trailing comment",
            r"MOVE DEFAULT TO GRAPH <urn:\U00000061;#b>",
            r"INSERT {} WHERE { FILTER(1<'\t>#') }",
            "COPY GRAPH <urn:a> TO DEFAULT",
            "ADD DEFAULT TO DEFAULT",
            "MOVE GRAPH <urn:x> TO GRAPH <urn:x>",
            "COPY DEFAULT TO DEFAULT",
            "INSERT DATA { <urn:s> <urn:p> \"\"\"};#\"\"\" ; <urn:q> 2 }",
            "DELETE { ?s ?p ?o } WHERE { ?s ?p ?o FILTER(?o < 2) }",
        ]
        .map(str::to_owned);
        batch(&operations).unwrap();
        for bad in [
            "PREFIX p: <urn:x>",
            "# comment only",
            "ADD DEFAULT TO DEFAULT; CLEAR ALL",
            r"INSERT {} WHERE { FILTER(1<'\t>#') }; CLEAR ALL",
            "CLEAR ALL; # comment\nCOPY DEFAULT TO DEFAULT",
            "MOVE DEFAULT TO DEFAULT; ADD DEFAULT TO DEFAULT",
            r"ADD <urn:\u0061#b> TO <urn:a#b>; CLEAR ALL",
        ] {
            assert!(batch(&[bad.into()]).is_err(), "{bad}");
        }
    }

    #[test]
    fn batch_counts_statements_around_triple_terms_and_reifiers() {
        for operation in [
            "INSERT DATA { <urn:s> <urn:p> <<(#> {\n<urn:a> <urn:b> <urn:c> )>> }",
            "INSERT {} WHERE { <urn:s> <urn:p> <<#> {\n<urn:a> <urn:b> <urn:c> >> }",
            "INSERT {} WHERE { FILTER(?x<<urn:a#b>) }",
        ] {
            assert_eq!(batch(&[operation.into()]).unwrap(), operation);
            let terminated = format!("{operation} # }}\r\n; # }}; CLEAR ALL");
            assert_eq!(
                batch(&[terminated]).unwrap(),
                format!("{operation} # }}\r\n")
            );
            for extra in [
                "CLEAR ALL",
                "ADD DEFAULT TO DEFAULT # }",
                "COPY # }\nDEFAULT TO DEFAULT",
            ] {
                let multiple = format!("{operation}; {extra}");
                let error = batch(std::slice::from_ref(&multiple)).unwrap_err();
                assert!(
                    error.to_string().contains("exactly one operation"),
                    "{multiple}: {error}"
                );
            }
        }
    }

    #[test]
    fn batch_rejects_signed_unicode_escapes_in_iris() {
        for escape in [r"\u+061", r"\u-061", r"\U+0000061", r"\U-0000061"] {
            let transfer = format!("ADD <urn:{escape}#b> TO <urn:a#b>");
            assert!(
                batch(std::slice::from_ref(&transfer)).is_err(),
                "{transfer}"
            );
            let multiple = format!("{transfer}; CLEAR ALL");
            assert!(
                batch(std::slice::from_ref(&multiple)).is_err(),
                "{multiple}"
            );
        }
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

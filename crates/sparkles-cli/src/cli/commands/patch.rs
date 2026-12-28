//! `sparkles patch`: apply RDF Patch files to a local database, one commit per file, or
//! send them to a server's patch endpoint.

use super::writes::InputOptions;
use crate::tools::rdfpatch::{binary_input, open};
use anyhow::Result;
use sparkles::codec::Codec;
use sparkles::store::{PatchOptions, StoreOptions};
use std::io::Read;
use std::path::{Path, PathBuf};

#[derive(clap::Args)]
pub struct PatchArgs {
    #[arg(long, required_unless_present = "server")]
    loc: Option<PathBuf>,
    /// Report the candidate change of one patch as JSON without committing it, on a local
    /// database or on a server that advertises write previews.
    #[arg(long, conflicts_with_all = ["create", "receipt"])]
    dry_run: bool,
    /// Write a versioned receipt to stdout for each completed write
    #[arg(long, value_parser = ["json", "jsonl"])]
    receipt: Option<String>,
    /// Create the local database if it is missing (main branch only).
    #[arg(long, requires = "loc")]
    create: bool,
    /// The patch files, `-` for standard input. `.trp` is the binary form, anything else
    /// the text form, unless --format says otherwise.
    #[arg(required = true)]
    files: Vec<PathBuf>,
    #[command(flatten)]
    input: InputOptions,
    /// The form of the patches: text or binary (RDF Thrift)
    #[arg(long, value_parser = ["text", "binary"])]
    format: Option<String>,
    /// A message recorded with each commit (shown by `log` and in /api/v1/datasets/{ds}/commits)
    #[arg(long)]
    message: Option<String>,
    /// A server to send the patches to instead of a local database (with --dataset)
    #[arg(long, env = "SPARKLES_SERVER")]
    server: Option<String>,
    /// The dataset on --server
    #[arg(long)]
    dataset: Option<String>,
    /// Allow plain http to a --server other than localhost
    #[arg(long)]
    insecure_http: bool,
}

/// The line `sparkles patch` prints for an outcome, as `sparkles update` prints one.
fn summary(o: &sparkles::store::PatchOutcome, ms: f64) -> String {
    let r = &o.receipt;
    let commit = if o.aborted {
        format!("aborted · head {}", r.commit.seq)
    } else if r.committed {
        format!("commit {}", r.commit.seq)
    } else {
        format!("no change · head {}", r.commit.seq)
    };
    let mut s = format!("inserted {} · deleted {} · {commit}", o.inserted, o.deleted);
    if o.prefixes_set + o.prefixes_removed > 0 {
        s.push_str(&format!(
            " · prefixes set {} · removed {}",
            o.prefixes_set, o.prefixes_removed
        ));
    }
    s.push_str(&format!(" · {ms:.2} ms"));
    s.push_str(&crate::cli::common::validation_note(
        r.validation.as_deref(),
    ));
    s
}

pub(super) fn binary(path: &Path, format: Option<&str>) -> bool {
    binary_input(
        path.to_str()
            .map(Codec::strip_extension)
            .map(Path::new)
            .unwrap_or(path),
        format,
    )
}

fn decoded(path: &Path) -> Result<Box<dyn Read>> {
    let mut file = open(path)?;
    let (codec, head) = super::writes::codec(&mut file, path, None)?;
    Ok(codec.reader(std::io::Cursor::new(head).chain(file), None)?)
}

pub fn run(a: PatchArgs, opts: StoreOptions, no_validate: bool) -> Result<()> {
    crate::cli::common::single_stdin(&a.files)?;
    if a.dry_run && a.files.len() != 1 {
        anyhow::bail!("--dry-run previews one patch commit at a time");
    }
    a.input
        .check(a.files.iter().any(|p| p.as_os_str() == "-"))?;
    let message = a
        .message
        .as_deref()
        .map(sparkles::annotations::validate_user_message)
        .transpose()?
        .flatten();
    let Some(loc) = a.loc else {
        let ds =
            crate::cli::common::remote_dataset("patch", a.server.as_deref(), a.dataset.as_deref())?;
        #[cfg(feature = "auth")]
        return super::writes::Writer::new(
            a.server.as_deref().expect("validated remote server"),
            a.insecure_http,
            &ds,
            message.as_deref(),
            a.receipt,
        )?
        .run(|writer| {
            if a.dry_run {
                writer.preview_patch(&a.files[0], a.format.as_deref(), &a.input)
            } else {
                writer.patches(&a.files, a.format.as_deref(), &a.input)
            }
        });
        #[cfg(not(feature = "auth"))]
        return crate::cli::common::no_remote(&ds, a.insecure_http);
    };
    let store = crate::cli::common::open_for_write(&loc, opts, no_validate, a.create)?;
    if a.dry_run {
        let path = &a.files[0];
        let result = store.apply_patch(
            decoded(path)?,
            &PatchOptions {
                binary: binary(path, a.format.as_deref()),
                write: sparkles::guard::WriteOptions {
                    message,
                    dry_run: Some(Default::default()),
                    ..Default::default()
                },
            },
        );
        return super::update::local_preview(
            "patch",
            &loc,
            &store,
            &sparkles::preview::catch(result)?,
        );
    }
    let many = a.files.len() > 1;
    let mut committed = 0;
    let batch = many && a.receipt.as_deref() == Some("json");
    let mut receipts = Vec::new();
    for path in &a.files {
        let t0 = std::time::Instant::now();
        let o = decoded(path)
            .and_then(|input| {
                Ok(store.apply_patch(
                    input,
                    &PatchOptions {
                        binary: binary(path, a.format.as_deref()),
                        write: sparkles::guard::WriteOptions {
                            message: message.clone(),
                            ..Default::default()
                        },
                    },
                )?)
            })
            .map_err(|e| {
                if matches!(
                    e.downcast_ref::<sparkles::Error>(),
                    Some(sparkles::Error::Rejected(_))
                ) {
                    e
                } else {
                    anyhow::anyhow!("{}: {e}", name(path))
                }
            });
        let o = match o {
            Err(error) if committed > 0 => {
                if batch {
                    crate::cli::report::patch_batch(&loc.to_string_lossy(), &receipts, true)?;
                }
                return Err(error.context(crate::cli::report::Partial(format!(
                    "partial patch application after {committed} commit(s)"
                ))));
            }
            other => other?,
        };
        committed += usize::from(o.receipt.committed);
        if batch {
            receipts.push(serde_json::to_value(&o.receipt)?);
        } else if a.receipt.is_some() {
            crate::cli::report::receipt(
                &loc,
                &store.branch_name(),
                "patch",
                &o.receipt,
                o.aborted,
            )?;
        }
        let line = format!(
            "{} @ {} · {}",
            loc.display(),
            store.branch_name(),
            summary(&o, t0.elapsed().as_secs_f64() * 1000.0)
        );
        if many {
            progress_note!("{}: {line}", name(path));
        } else {
            progress_note!("{line}");
        }
    }
    if batch {
        crate::cli::report::patch_batch(&loc.to_string_lossy(), &receipts, false)?;
    }
    Ok(())
}

fn name(p: &Path) -> String {
    if p.as_os_str() == "-" {
        "<stdin>".into()
    } else {
        p.display().to_string()
    }
}

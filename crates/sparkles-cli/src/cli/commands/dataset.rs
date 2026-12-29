//! Dataset management over a stopped server's catalog or the HTTP API.
use crate::cli::progress::{Bar, QuietArg};
use crate::cli::style::{Column, Style, Table, sanitize_inline};
use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use serde_json::{Value as J, json};
use sparkles::catalog::{CloneRequest, CreateDataset, DatasetInfo, DatasetKind};
use sparkles::store::StoreOptions;
use std::path::PathBuf;

#[derive(Args, Debug)]
pub struct Target {
    /// A stopped server's data directory (takes its catalog lock)
    #[arg(long, required_unless_present = "server")]
    data_dir: Option<PathBuf>,
    /// Manage a running server instead
    #[arg(long, env = "SPARKLES_SERVER")]
    server: Option<String>,
    #[arg(long)]
    insecure_http: bool,
    #[arg(long, default_value = "text", value_parser = ["text", "json"])]
    format: String,
    #[arg(long)]
    json: bool,
}

#[derive(Subcommand, Debug)]
pub enum DatasetCmd {
    /// List datasets
    List {
        #[command(flatten)]
        target: Target,
    },
    /// Create a dataset
    Create {
        #[command(flatten)]
        target: Target,
        name: String,
        #[arg(long, default_value = "persistent", value_parser = ["persistent", "mem", "memory"])]
        kind: String,
    },
    /// Delete a dataset and its managed storage
    Delete {
        #[command(flatten)]
        target: Target,
        name: String,
    },
    /// Rename a dataset, preserving its UUID
    Rename {
        #[command(flatten)]
        target: Target,
        name: String,
        new_name: String,
    },
    /// Clone a consistent dataset snapshot
    Clone {
        #[command(flatten)]
        target: Target,
        source: String,
        name: String,
        #[arg(long)]
        at: Option<String>,
        #[arg(long, default_value = "copy", value_parser = ["copy", "drop"])]
        inferences: String,
        /// `copy` the job records under new ids, with unfinished work paused, or `drop`
        /// them
        #[arg(long, default_value = "drop", value_parser = ["copy", "drop"])]
        jobs: String,
        #[command(flatten)]
        quiet: QuietArg,
    },
}
impl DatasetCmd {
    fn target(&self) -> &Target {
        match self {
            Self::List { target }
            | Self::Create { target, .. }
            | Self::Delete { target, .. }
            | Self::Rename { target, .. }
            | Self::Clone { target, .. } => target,
        }
    }
}

fn info(d: DatasetInfo) -> J {
    json!({"name": d.name, "id": d.id, "type": d.kind, "path": d.path,
        "attached": d.attached, "reservedBy": d.reserved_by})
}

pub fn run(cmd: DatasetCmd, opts: StoreOptions) -> Result<()> {
    let attempted = cmd.target().data_dir.as_ref().and_then(|_| match &cmd {
        DatasetCmd::Create { name, .. } => Some(("dataset_created", name.clone())),
        DatasetCmd::Delete { name, .. } => Some(("dataset_deleted", name.clone())),
        DatasetCmd::Clone { name, .. } => Some(("dataset_cloned", name.clone())),
        _ => None,
    });
    let actor = crate::audit::Actor::local();
    let result = run_inner(cmd, opts, &actor);
    if let (Some((operation, name)), Err(error)) = (attempted, &result) {
        actor.failed(
            operation,
            Some(&name),
            error
                .downcast_ref::<sparkles::Error>()
                .map_or("operation-failed", |e| e.code()),
        );
    }
    result
}

fn run_inner(cmd: DatasetCmd, opts: StoreOptions, actor: &crate::audit::Actor) -> Result<()> {
    if super::branch::branch().is_some() {
        bail!("dataset commands manage whole datasets; --branch is not supported");
    }
    let target = cmd.target();
    let value = if let Some(dir) = &target.data_dir {
        let catalog = sparkles::Catalog::open(dir, opts.into())?;
        match &cmd {
            DatasetCmd::List { .. } => {
                json!({"datasets": catalog.list().into_iter().map(info).collect::<Vec<_>>()})
            }
            DatasetCmd::Create { name, kind, .. } => {
                let created = catalog.create(
                    name,
                    &CreateDataset {
                        kind: if kind == "persistent" {
                            DatasetKind::Persistent
                        } else {
                            DatasetKind::Memory
                        },
                        ..Default::default()
                    },
                )?;
                crate::audit::dataset(
                    "dataset_created",
                    Some(name),
                    Some(created.dataset_id()),
                    actor,
                    crate::audit::Fields {
                        kind: Some(if kind == "persistent" {
                            "persistent"
                        } else {
                            "mem"
                        }),
                        declared: Some(false),
                        ..Default::default()
                    },
                );
                drop(created);
                info(catalog.info(name).context("created dataset")?)
            }
            DatasetCmd::Delete { name, .. } => {
                // the identity comes from the delete itself, which also covers a dataset
                // that failed to open and is not listed
                let Some(deleted) = catalog.delete_identified(name)? else {
                    bail!("no dataset /{name}");
                };
                crate::audit::dataset(
                    "dataset_deleted",
                    Some(name),
                    deleted.id,
                    actor,
                    Default::default(),
                );
                json!({"deleted": name})
            }
            DatasetCmd::Rename { name, new_name, .. } => {
                drop(catalog.rename(name, new_name)?);
                info(catalog.info(new_name).context("renamed dataset")?)
            }
            DatasetCmd::Clone {
                source,
                name,
                at,
                inferences,
                jobs,
                quiet,
                ..
            } => {
                let request = CloneRequest {
                    spec: sparkles::cloning::Spec {
                        at: at.as_deref().map(str::parse).transpose()?,
                        inferences: sparkles::cloning::Inferences::parse(inferences)
                            .context("inferences")?,
                        jobs: sparkles::cloning::JobRecords::parse(jobs).context("jobs")?,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                let reservation =
                    catalog.reserve(name, sparkles::catalog::ReservationKind::Clone, "clone")?;
                let source_dataset = catalog
                    .get(source)
                    .ok_or_else(|| sparkles::Error::NotFound(format!("no dataset /{source}")))?;
                let bar = Bar::new(quiet.quiet);
                let (created, report) = catalog.clone_from_reserved(
                    &source_dataset,
                    reservation,
                    &request,
                    &bar.control(),
                )?;
                bar.finish();
                crate::audit::dataset(
                    "dataset_cloned",
                    Some(name),
                    Some(created.dataset_id()),
                    actor,
                    crate::audit::Fields {
                        source: Some(source),
                        source_id: Some(report.forked_from.id),
                        source_commit: Some(report.forked_from.seq),
                        ..Default::default()
                    },
                );
                drop(created);
                info(catalog.info(name).context("cloned dataset")?)
            }
        }
    } else {
        remote(&cmd)?
    };
    if target.json || target.format == "json" {
        let mut value = value;
        let action = match &cmd {
            DatasetCmd::List { .. } => None,
            DatasetCmd::Create { .. } => Some("dataset create"),
            DatasetCmd::Rename { .. } => Some("dataset rename"),
            DatasetCmd::Delete { .. } => Some("dataset delete"),
            DatasetCmd::Clone { .. } => Some("dataset clone"),
        };
        if let Some(command) = action {
            value["command"] = command.into();
            value["status"] = "ok".into();
        }
        println!("{}", serde_json::to_string(&value)?);
    } else if let Some(datasets) = value["datasets"].as_array() {
        write_dataset_table(&mut std::io::stdout().lock(), datasets, Style::stdout())?;
    } else if let Some(name) = value["deleted"].as_str() {
        let style = Style::stdout();
        let name = sanitize_inline(name);
        if style.is_enabled() {
            println!("{}", style.badge_ok(&format!("deleted /{name}")));
        } else {
            println!("deleted /{name}");
        }
    } else {
        let style = Style::stdout();
        let name = sanitize_inline(value["name"].as_str().unwrap_or(""));
        let id = sanitize_inline(value["id"].as_str().unwrap_or(""));
        if style.is_enabled() {
            println!(
                "{} {}",
                style.bold_accent(format_args!("/{name}")),
                style.dim(&id)
            );
        } else {
            println!("/{name} {id}");
        }
    }
    Ok(())
}

fn write_dataset_table(
    out: &mut impl std::io::Write,
    datasets: &[J],
    style: Style,
) -> std::io::Result<()> {
    let mut table = Table::new(
        style,
        vec![
            Column::left("name"),
            Column::left("type"),
            Column::left("id"),
        ],
    );
    for d in datasets {
        let name = sanitize_inline(d["name"].as_str().unwrap_or(""));
        let raw_kind = d["type"].as_str().unwrap_or("");
        let kind = sanitize_inline(raw_kind);
        let id = sanitize_inline(d["id"].as_str().unwrap_or(""));
        let kind_cell = match raw_kind {
            "persistent" => style.ok(&kind),
            "mem" | "memory" => style.warn(&kind),
            _ => kind,
        };
        table.row([style.bold(&name), kind_cell, style.dim(&id)]);
    }
    table.write_to(out)
}

#[cfg(feature = "auth")]
fn remote(cmd: &DatasetCmd) -> Result<J> {
    use crate::remote::{JsonBody, Remote};
    use reqwest::Method;
    let target = cmd.target();
    let remote = Remote::open(target.server.as_deref(), target.insecure_http)?;
    let valid = |name: &str| -> Result<()> {
        if !sparkles::catalog::valid_name(name) {
            bail!("invalid dataset name {name:?}");
        }
        Ok(())
    };
    let (method, path, body, dataset) = match cmd {
        DatasetCmd::List { .. } => (Method::GET, "/api/v1/datasets".into(), None, None),
        DatasetCmd::Create { name, kind, .. } => {
            valid(name)?;
            (
                Method::POST,
                "/api/v1/datasets".into(),
                Some(json!({"dbName": name,
                "dbType": if kind == "persistent" {"persistent"} else {"mem"}})),
                None,
            )
        }
        DatasetCmd::Delete { name, .. } => {
            valid(name)?;
            (
                Method::DELETE,
                format!("/api/v1/datasets/{name}"),
                None,
                Some(name.as_str()),
            )
        }
        DatasetCmd::Rename { name, new_name, .. } => {
            valid(name)?;
            valid(new_name)?;
            (
                Method::PATCH,
                format!("/api/v1/datasets/{name}"),
                Some(json!({"name": new_name})),
                Some(name.as_str()),
            )
        }
        DatasetCmd::Clone {
            source,
            name,
            at,
            inferences,
            jobs,
            ..
        } => {
            valid(source)?;
            valid(name)?;
            (
                Method::POST,
                format!("/api/v1/datasets/{source}/clone"),
                Some(json!({"name": name, "at": at, "inferences": inferences, "jobs": jobs})),
                Some(source.as_str()),
            )
        }
    };
    let response =
        crate::cli::common::send_remote_request(&remote, method, &path, dataset, body.as_ref())?;
    if let DatasetCmd::Delete { name, .. } = cmd {
        return Ok(json!({"deleted": name}));
    }
    let mut value = response.json_value()?;
    if let DatasetCmd::Clone { quiet, .. } = cmd {
        let bar = Bar::new(quiet.quiet);
        let id = value["id"].as_str().context("clone task id")?.to_string();
        loop {
            value = crate::cli::common::send_remote_json(
                &remote,
                Method::GET,
                &format!("/api/v1/server/tasks/{id}"),
                dataset,
                None,
            )?;
            match value["state"].as_str() {
                Some("done") => {
                    bar.finish();
                    break;
                }
                Some("failed" | "cancelled" | "superseded") => {
                    bail!("clone task {id}: {}", value["message"])
                }
                _ => {
                    bar.show_task(&value);
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
            }
        }
    }
    if let DatasetCmd::Create { name, .. }
    | DatasetCmd::Clone { name, .. }
    | DatasetCmd::Rename { new_name: name, .. } = cmd
    {
        return crate::cli::common::send_remote_json(
            &remote,
            Method::GET,
            &format!("/api/v1/datasets/{name}"),
            Some(name),
            None,
        );
    }
    Ok(value)
}

#[cfg(not(feature = "auth"))]
fn remote(_: &DatasetCmd) -> Result<J> {
    crate::cli::common::remote_unavailable()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::style::strip_ansi;

    #[test]
    fn dataset_table_aligns_plain_and_styled() {
        let rows = vec![
            json!({"name": "wiki", "type": "persistent", "id": "id-1"}),
            json!({"name": "scratch", "type": "mem", "id": "id-2"}),
        ];
        let mut plain_buf = Vec::new();
        write_dataset_table(&mut plain_buf, &rows, Style::plain()).unwrap();
        let plain = String::from_utf8(plain_buf).unwrap();
        assert!(!plain.contains('\x1b'));
        assert!(plain.starts_with("name     type        id\n"));

        let mut styled_buf = Vec::new();
        write_dataset_table(&mut styled_buf, &rows, Style::styled()).unwrap();
        let styled = String::from_utf8(styled_buf).unwrap();
        assert!(styled.contains('\x1b'));
        assert_eq!(strip_ansi(&styled), plain);
    }

    #[test]
    fn dataset_table_sanitizes_untrusted_values() {
        let rows = vec![json!({
            "name": "ds\x1b[31m\nfake",
            "type": "persistent",
            "id": "id\x1b]0;pwn\x07\u{9b}1m\r"
        })];
        let mut plain_buf = Vec::new();
        write_dataset_table(&mut plain_buf, &rows, Style::plain()).unwrap();
        let plain = String::from_utf8(plain_buf).unwrap();
        assert!(!plain.contains('\x1b'));
        assert!(!plain.contains('\x07'));
        assert!(!plain.contains('\r'));
        assert!(!plain.contains('\u{9b}'));
        assert_eq!(plain.lines().count(), 3);

        let mut styled_buf = Vec::new();
        write_dataset_table(&mut styled_buf, &rows, Style::styled()).unwrap();
        let styled = String::from_utf8(styled_buf).unwrap();
        assert!(!styled.contains('\x07'));
        assert!(!styled.contains('\r'));
        assert!(!styled.contains('\u{9b}'));
        assert_eq!(strip_ansi(&styled), plain);
    }
}

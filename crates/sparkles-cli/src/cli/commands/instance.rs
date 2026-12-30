//! Offline management of named targets. Never open a workspace or a login.
use super::serve::plan;
use crate::cli::style::sanitize_inline;
use anyhow::{Context, Result, ensure};
use clap::{Args, Subcommand};
use serde_json::{Value, json};
use sparkles_runtime::config::{
    Documents,
    edit::{self, Change},
    instances::{Environment, Instance, base_url},
    layout::{Layout, Roots},
};
use std::path::PathBuf;

#[derive(Args)]
pub struct InstanceArgs {
    /// Read a version 1 root. Repeat to compose roots.
    #[arg(long, global = true, value_name = "PATH")]
    config: Vec<PathBuf>,
    /// Choose the loaded root to edit when several are present.
    #[arg(long, global = true, value_name = "PATH")]
    edit_root: Option<PathBuf>,
    /// Allow plain HTTP outside loopback for this invocation only.
    #[arg(long, global = true)]
    insecure_http: bool,
    #[command(subcommand)]
    cmd: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Register one managed workspace, existing catalog or literal deployment URL.
    Add(Add),
    /// Show targets, environments, origins and selections without connecting.
    List {
        #[arg(long, default_value="text", value_parser=["text","json"])]
        format: String,
    },
    /// Change or clear the default target for CLI commands.
    SetDefault(Selection),
    /// Change or clear the startup selection.
    SetStartup(Selection),
    /// Remove a definition without deleting data or credentials.
    Remove { name: String },
}

#[derive(Args)]
#[command(group(clap::ArgGroup::new("target").required(true).args(["embedded","data_dir","server"])))]
struct Add {
    name: String,
    /// Use a managed workspace.
    #[arg(long)]
    embedded: bool,
    /// Register an existing catalog directory.
    #[arg(long)]
    data_dir: Option<PathBuf>,
    /// Use an explicit HTTP(S) deployment base URL.
    #[arg(long)]
    server: Option<String>,
    #[arg(long)]
    environment: Environment,
    #[arg(long)]
    layout: Option<Layout>,
    #[arg(long)]
    dataset: Option<String>,
}

#[derive(Args)]
struct Selection {
    #[arg(required_unless_present = "clear", conflicts_with = "clear")]
    name: Option<String>,
    #[arg(long)]
    clear: bool,
}

impl Add {
    fn change(self, insecure: bool) -> Result<Change> {
        let mut entry = json!({"environment": self.environment});
        if let Some(server) = self.server {
            entry["kind"] = json!("remote");
            entry["url"] = json!(base_url(&server, insecure)?);
        } else {
            entry["kind"] = json!("embedded");
            ensure!(
                matches!(self.environment, Environment::Local),
                "embedded instances require --environment local"
            );
            if let Some(path) = self.data_dir {
                ensure!(
                    path.is_dir(),
                    "no such catalog directory {}",
                    path.display()
                );
                entry["dataDir"] = json!(std::path::absolute(path)?);
            }
        }
        if let Some(dataset) = self.dataset {
            entry["dataset"] = json!(dataset);
        }
        if let Some(layout) = self.layout {
            entry["storage"] = json!({"layout":layout});
        }
        Ok(Change::Add(self.name, entry))
    }
}

fn list(roots: Roots, insecure: bool, format: &str) -> Result<()> {
    let mut docs = Documents::read(&roots.paths)?;
    let instances = plan::client(&mut docs, insecure)?;
    let fallback = instances.storage.map_or(roots.layout, |s| s.layout);
    let mut rows = serde_json::Map::new();
    for (name, entry) in instances.entries {
        let mut row = json!(entry);
        row["origin"] = json!(docs.origins[&format!("instances.{name}")]);
        row["layout"] = json!(entry.layout(fallback));
        row["target"] = match entry {
            Instance::Remote { ref url, .. } => json!(url),
            Instance::Embedded { .. } => json!(entry.catalog(&name, fallback)?),
        };
        if format == "text" {
            let field = |key: &str| sanitize_inline(row[key].as_str().unwrap_or_default());
            println!(
                "{name}\t{}\t{}\t{}\t{}",
                field("kind"),
                field("environment"),
                field("target"),
                field("origin")
            );
        }
        rows.insert(name, row);
    }
    if format == "text" {
        println!(
            "Default: {}\nStartup: {}",
            instances.default.as_deref().unwrap_or("-"),
            instances.startup.as_deref().unwrap_or("-")
        );
    } else {
        let value = json!({"instances": Value::Object(rows), "defaultInstance":instances.default,"startupInstance":instances.startup});
        println!("{}", serde_json::to_string_pretty(&value)?);
    }
    Ok(())
}

pub fn run(args: InstanceArgs) -> Result<()> {
    let mut roots = Roots::discover(args.config)?;
    let change = match args.cmd {
        Action::List { format } => {
            ensure!(args.edit_root.is_none(), "--edit-root requires an edit");
            return list(roots, args.insecure_http, &format);
        }
        Action::Add(add) => add.change(args.insecure_http)?,
        Action::SetDefault(s) => Change::Select("defaultInstance", s.name),
        Action::SetStartup(s) => Change::Select("startupInstance", s.name),
        Action::Remove { name } => Change::Remove(name),
    };
    let create = roots.paths.is_empty();
    if create {
        roots
            .paths
            .push(roots.layout.config()?.join("sparkles.jsonc"));
    }
    let root = match args.edit_root {
        Some(path) => {
            let selected = std::path::absolute(path)?;
            roots
                .paths
                .iter()
                .find(|p| std::path::absolute(p).is_ok_and(|p| p == selected))
                .context("--edit-root must name one of the loaded roots")?
        }
        None => {
            ensure!(
                roots.paths.len() == 1,
                "multiple roots, specify --edit-root PATH"
            );
            &roots.paths[0]
        }
    };
    edit::commit(&roots.paths, root, create, change, |docs| {
        plan::client(docs, args.insecure_http).map(drop)
    })
    .with_context(|| format!("editing {}", root.display()))
}

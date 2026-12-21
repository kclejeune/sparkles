//! `sparkles replication` CLI subcommands (spec F10 §2.8, §2.7).

use super::config::{BulkMode, build_replication_url, parse_duration_or_secs, read_token_file};
use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use serde_json::{Value as J, json};
use sparkles::commit::{self, rfc3339_ms};
use sparkles::replication::read_replication_file;
use sparkles::store::{Store, StoreOptions};
use std::path::PathBuf;
use std::time::Duration;

/// Manage dataset replication (status, promote, demote, pause, resume, reseed, follow).
#[derive(Args, Debug)]
pub struct ReplicationCmd {
    #[command(subcommand)]
    pub action: ReplicationAction,
}

#[derive(Subcommand, Debug)]
pub enum ReplicationAction {
    /// Show replication role, lineage, followers or lag (`--server` or offline `--loc`)
    Status {
        #[arg(long)]
        server: Option<String>,
        #[arg(long)]
        dataset: Option<String>,
        /// Offline database directory (mutually exclusive with `--server`)
        #[arg(long)]
        loc: Option<PathBuf>,
        #[arg(long)]
        token: Option<String>,
        #[arg(long)]
        token_file: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Manually promote a replica to a writable primary (`--server` or offline `--loc`)
    Promote {
        #[arg(long)]
        server: Option<String>,
        #[arg(long)]
        dataset: Option<String>,
        /// Offline database directory (mutually exclusive with `--server`)
        #[arg(long)]
        loc: Option<PathBuf>,
        /// Duration to wait for replica catch-up before promoting (online only, e.g. `10s`, `1m`, or seconds)
        #[arg(long, default_value = "0s", value_parser = parse_duration_or_secs)]
        catch_up: Duration,
        #[arg(long)]
        token: Option<String>,
        #[arg(long)]
        token_file: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Demote a dataset so it refuses all writes
    Demote {
        #[arg(long)]
        server: String,
        #[arg(long)]
        dataset: String,
        #[arg(long)]
        token: Option<String>,
        #[arg(long)]
        token_file: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Pause a replica follower without changing its role
    Pause {
        #[arg(long)]
        server: String,
        #[arg(long)]
        dataset: String,
        #[arg(long)]
        token: Option<String>,
        #[arg(long)]
        token_file: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Resume a paused replica follower
    Resume {
        #[arg(long)]
        server: String,
        #[arg(long)]
        dataset: String,
        #[arg(long)]
        token: Option<String>,
        #[arg(long)]
        token_file: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Reseed a replica from a fresh verified primary capture (keeps `.replaced-*`)
    Reseed {
        #[arg(long)]
        server: String,
        #[arg(long)]
        dataset: String,
        #[arg(long)]
        token: Option<String>,
        #[arg(long)]
        token_file: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Point a replica or demoted dataset at an upstream primary URL
    Follow {
        #[arg(long)]
        server: String,
        #[arg(long)]
        dataset: String,
        /// Upstream primary server URL
        #[arg(long)]
        primary: String,
        /// Upstream dataset name (defaults to `--dataset`)
        #[arg(long)]
        primary_dataset: Option<String>,
        #[arg(long)]
        allow_http: bool,
        #[arg(long)]
        advertise: bool,
        #[arg(long)]
        token: Option<String>,
        #[arg(long)]
        token_file: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
}

fn resolve_bearer(token: Option<String>, token_file: Option<PathBuf>) -> Result<Option<String>> {
    if let Some(t) = token {
        return Ok(Some(t));
    }
    if let Some(p) = token_file {
        return Ok(Some(read_token_file(&p)?));
    }
    Ok(None)
}

fn http_call(
    method: reqwest::Method,
    url: &str,
    bearer: Option<&str>,
    body: Option<J>,
) -> Result<J> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    rt.block_on(async {
        let client = reqwest::Client::builder()
            .tls_certs_merge(sparkles::outbound::fallback_roots()?)
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        let mut req = client.request(method, url);
        if let Some(tok) = bearer {
            req = req.bearer_auth(tok);
        }
        if let Some(b) = body {
            let bytes = serde_json::to_vec(&b)?;
            req = req
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(bytes);
        }
        let resp = req
            .send()
            .await
            .with_context(|| format!("requesting {url}"))?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            bail!("server returned {status}: {text}");
        }
        if text.trim().is_empty() {
            Ok(json!({ "status": "ok" }))
        } else {
            serde_json::from_str(&text).with_context(|| format!("decoding JSON from {url}"))
        }
    })
}

fn print_value(val: &J, as_json: bool) -> Result<()> {
    if as_json {
        println!("{}", serde_json::to_string(val)?);
    } else {
        println!("{}", serde_json::to_string_pretty(val)?);
    }
    Ok(())
}

/// Run offline `sparkles replication status --loc DB` strictly read-only without
/// creating, mutating, or recovering the database on disk (P3-1).
pub fn offline_status(loc: &std::path::Path) -> Result<J> {
    if !loc.is_dir() {
        bail!("database directory does not exist: {}", loc.display());
    }
    let ds_json_path = loc.join("dataset.json");
    if !ds_json_path.is_file() {
        bail!(
            "not a Sparkles database directory (missing {}): {}",
            ds_json_path.display(),
            loc.display()
        );
    }
    let raw_ds = std::fs::read_to_string(&ds_json_path)
        .with_context(|| format!("reading {}", ds_json_path.display()))?;
    let ds_val: J = serde_json::from_str(&raw_ds)
        .with_context(|| format!("parsing {}", ds_json_path.display()))?;
    let dataset_id = ds_val
        .get("id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow::anyhow!("{} is missing 'id'", ds_json_path.display()))?;
    let _ = uuid::Uuid::parse_str(dataset_id)
        .with_context(|| format!("invalid dataset id in {}", ds_json_path.display()))?;
    let lineage = commit::read_dataset_lineage(loc)
        .with_context(|| format!("reading lineage from {}", loc.display()))?;

    let catalog_path = loc.join("commits.bin");
    let (_, commits) = commit::read_catalog(&catalog_path)
        .with_context(|| format!("reading {}", catalog_path.display()))?
        .ok_or_else(|| anyhow::anyhow!("missing commit catalog at {}", catalog_path.display()))?;
    let head = commits
        .last()
        .ok_or_else(|| anyhow::anyhow!("empty commit catalog at {}", catalog_path.display()))?;

    let rep = read_replication_file(loc)
        .with_context(|| format!("reading replication.json from {}", loc.display()))?
        .unwrap_or_default();
    let role = rep
        .role()
        .with_context(|| format!("invalid role in {}/replication.json", loc.display()))?;

    Ok(json!({
        "loc": loc.display().to_string(),
        "role": role.as_str(),
        "datasetId": dataset_id,
        "lineage": lineage,
        "head": {
            "seq": head.seq,
            "timestamp": rfc3339_ms(head.timestamp_ms),
            "kind": head.kind.name(),
            "quads": head.quads,
        },
        "primary": role.primary_ref(),
        "appliedStreamPos": rep.applied_stream_pos,
        "lastRecordHash": rep.last_record_hash,
        "settingsTag": rep.settings_tag,
    }))
}

/// Run offline `sparkles replication promote --loc DB`.
pub fn offline_promote(loc: &std::path::Path) -> Result<J> {
    let store = Store::open(loc, StoreOptions::default())
        .with_context(|| format!("opening database at {}", loc.display()))?;
    let (new_id, entry) = store
        .promote()
        .with_context(|| format!("promoting replica at {}", loc.display()))?;
    Ok(json!({
        "loc": loc.display().to_string(),
        "role": "primary",
        "datasetId": new_id.to_string(),
        "forkedFrom": {
            "id": entry.id.to_string(),
            "seq": entry.end,
        },
        "lineage": store.lineage(),
    }))
}

pub fn run(cmd: ReplicationCmd) -> Result<()> {
    match cmd.action {
        ReplicationAction::Status {
            server,
            dataset,
            loc,
            token,
            token_file,
            json: as_json,
        } => {
            if let Some(path) = loc {
                if server.is_some() {
                    bail!("--loc and --server are mutually exclusive");
                }
                let val = offline_status(&path)?;
                return print_value(&val, as_json);
            }
            let srv = server.ok_or_else(|| anyhow::anyhow!("specify --server URL or --loc DB"))?;
            let ds =
                dataset.ok_or_else(|| anyhow::anyhow!("--dataset is required with --server"))?;
            let bearer = resolve_bearer(token, token_file)?;
            let url = build_replication_url(&srv, &["$", "replication", &ds], &[])?;
            let val = http_call(reqwest::Method::GET, url.as_str(), bearer.as_deref(), None)?;
            print_value(&val, as_json)
        }
        ReplicationAction::Promote {
            server,
            dataset,
            loc,
            catch_up,
            token,
            token_file,
            json: as_json,
        } => {
            if let Some(path) = loc {
                if server.is_some() {
                    bail!("--loc and --server are mutually exclusive");
                }
                let val = offline_promote(&path)?;
                return print_value(&val, as_json);
            }
            let srv = server.ok_or_else(|| anyhow::anyhow!("specify --server URL or --loc DB"))?;
            let ds =
                dataset.ok_or_else(|| anyhow::anyhow!("--dataset is required with --server"))?;
            let bearer = resolve_bearer(token, token_file)?;
            let url = build_replication_url(&srv, &["$", "replication", &ds, "promote"], &[])?;
            let body = json!({ "catchUpSeconds": catch_up.as_secs() });
            let val = http_call(
                reqwest::Method::POST,
                url.as_str(),
                bearer.as_deref(),
                Some(body),
            )?;
            print_value(&val, as_json)
        }
        ReplicationAction::Demote {
            server,
            dataset,
            token,
            token_file,
            json: as_json,
        } => {
            let bearer = resolve_bearer(token, token_file)?;
            let url =
                build_replication_url(&server, &["$", "replication", &dataset, "demote"], &[])?;
            let val = http_call(reqwest::Method::POST, url.as_str(), bearer.as_deref(), None)?;
            print_value(&val, as_json)
        }
        ReplicationAction::Pause {
            server,
            dataset,
            token,
            token_file,
            json: as_json,
        } => {
            let bearer = resolve_bearer(token, token_file)?;
            let url =
                build_replication_url(&server, &["$", "replication", &dataset, "pause"], &[])?;
            let val = http_call(reqwest::Method::POST, url.as_str(), bearer.as_deref(), None)?;
            print_value(&val, as_json)
        }
        ReplicationAction::Resume {
            server,
            dataset,
            token,
            token_file,
            json: as_json,
        } => {
            let bearer = resolve_bearer(token, token_file)?;
            let url =
                build_replication_url(&server, &["$", "replication", &dataset, "resume"], &[])?;
            let val = http_call(reqwest::Method::POST, url.as_str(), bearer.as_deref(), None)?;
            print_value(&val, as_json)
        }
        ReplicationAction::Reseed {
            server,
            dataset,
            token,
            token_file,
            json: as_json,
        } => {
            let bearer = resolve_bearer(token, token_file)?;
            let url =
                build_replication_url(&server, &["$", "replication", &dataset, "reseed"], &[])?;
            let val = http_call(reqwest::Method::POST, url.as_str(), bearer.as_deref(), None)?;
            print_value(&val, as_json)
        }
        ReplicationAction::Follow {
            server,
            dataset,
            primary,
            primary_dataset,
            allow_http,
            advertise,
            token,
            token_file,
            json: as_json,
        } => {
            if !sparkles::catalog::valid_name(&dataset) {
                bail!("invalid dataset name '{dataset}'");
            }
            let bearer = resolve_bearer(token, token_file)?;
            let url =
                build_replication_url(&server, &["$", "replication", &dataset, "follow"], &[])?;
            let body = json!({
                "primary": primary,
                "dataset": primary_dataset,
                "allowHttp": allow_http,
                "advertise": advertise,
                "bulk": BulkMode::Copy,
            });
            let val = http_call(
                reqwest::Method::POST,
                url.as_str(),
                bearer.as_deref(),
                Some(body),
            )?;
            print_value(&val, as_json)
        }
    }
}

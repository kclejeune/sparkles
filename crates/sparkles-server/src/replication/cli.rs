//! `sparkles replication` CLI subcommands (spec F10 §2.8, §2.7).

use super::config::{BulkMode, read_token_file};
use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use serde_json::{Value as J, json};
use sparkles::commit::rfc3339_ms;
use sparkles::store::{Store, StoreOptions};
use std::path::PathBuf;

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
        /// Seconds to wait for replica catch-up before promoting (online only)
        #[arg(long, default_value_t = 0)]
        catch_up: u64,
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

/// Run offline `sparkles replication status --loc DB`.
pub fn offline_status(loc: &std::path::Path) -> Result<J> {
    let store = Store::open(loc, StoreOptions::default())
        .with_context(|| format!("opening database at {}", loc.display()))?;
    let head = store.head_commit();
    let role = store.role();
    let rep = store.replication_file();
    Ok(json!({
        "loc": loc.display().to_string(),
        "role": role.as_str(),
        "datasetId": store.dataset_id().to_string(),
        "lineage": store.lineage(),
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
        "previousDatasetId": entry.id.to_string(),
        "forkSeq": entry.end,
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
            let url = format!("{}/$/replication/{ds}", srv.trim_end_matches('/'));
            let val = http_call(reqwest::Method::GET, &url, bearer.as_deref(), None)?;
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
            let url = format!("{}/$/replication/{ds}/promote", srv.trim_end_matches('/'));
            let body = json!({ "catchUpSeconds": catch_up });
            let val = http_call(reqwest::Method::POST, &url, bearer.as_deref(), Some(body))?;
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
            let url = format!(
                "{}/$/replication/{dataset}/demote",
                server.trim_end_matches('/')
            );
            let val = http_call(reqwest::Method::POST, &url, bearer.as_deref(), None)?;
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
            let url = format!(
                "{}/$/replication/{dataset}/pause",
                server.trim_end_matches('/')
            );
            let val = http_call(reqwest::Method::POST, &url, bearer.as_deref(), None)?;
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
            let url = format!(
                "{}/$/replication/{dataset}/resume",
                server.trim_end_matches('/')
            );
            let val = http_call(reqwest::Method::POST, &url, bearer.as_deref(), None)?;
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
            let url = format!(
                "{}/$/replication/{dataset}/reseed",
                server.trim_end_matches('/')
            );
            let val = http_call(reqwest::Method::POST, &url, bearer.as_deref(), None)?;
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
            let bearer = resolve_bearer(token, token_file)?;
            let url = format!(
                "{}/$/replication/{dataset}/follow",
                server.trim_end_matches('/')
            );
            let body = json!({
                "primary": primary,
                "dataset": primary_dataset,
                "allowHttp": allow_http,
                "advertise": advertise,
                "bulk": BulkMode::Copy,
            });
            let val = http_call(reqwest::Method::POST, &url, bearer.as_deref(), Some(body))?;
            print_value(&val, as_json)
        }
    }
}

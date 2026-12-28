//! `sparkles compaction`: a dataset's automatic compaction settings, on a local database
//! directory or on a server: print the policy and what it sees, set settings, or go back
//! to the server's.

use anyhow::{Result, bail};
use clap::Args;
use serde_json::Value as J;
use sparkles::store::{CompactionPolicy, CompactionSettings, StoreOptions};
use std::path::PathBuf;

#[derive(Args, Debug)]
pub struct CompactionArgs {
    /// Database directory
    #[arg(long, required_unless_present = "server")]
    pub loc: Option<PathBuf>,
    /// Set a setting: enabled, minDeltaQuads, deltaRatio, maxDeltaQuads, maxDeltaMb,
    /// maxWalMb, idleSeconds, maxAgeSeconds, minIntervalSeconds or partial (repeatable)
    #[arg(long, value_name = "KEY=VALUE", conflicts_with = "default")]
    pub set: Vec<String>,
    /// Remove the dataset's own settings, so that the server's apply
    #[arg(long)]
    pub default: bool,
    /// text or json
    #[arg(long, default_value = "text", value_parser = crate::cli::report::text_or_json)]
    pub format: String,
    /// A server to ask instead of a local database (with --dataset); changing the
    /// settings there needs admin on the dataset
    #[arg(long, env = "SPARKLES_SERVER")]
    pub server: Option<String>,
    /// The dataset on --server
    #[arg(long, requires = "server")]
    pub dataset: Option<String>,
    /// Allow plain http to a --server other than localhost
    #[arg(long)]
    pub insecure_http: bool,
}

pub fn run(a: CompactionArgs, opts: StoreOptions) -> Result<()> {
    let mut status = match &a.loc {
        Some(loc) => local(loc, &a, opts)?,
        None => remote(&a)?,
    };
    if let Some(object) = status.as_object_mut() {
        object.insert("version".into(), crate::cli::report::VERSION.into());
    }
    print(&status, &a.format)
}

/// The settings `--set` makes, on top of `own`.
fn apply_sets(mut own: CompactionSettings, sets: &[String]) -> Result<CompactionSettings> {
    for kv in sets {
        let Some((k, v)) = kv.split_once('=') else {
            bail!("--set expects KEY=VALUE, not {kv:?}");
        };
        own.set(k.trim(), v)?;
    }
    Ok(own)
}

fn local(loc: &std::path::Path, a: &CompactionArgs, opts: StoreOptions) -> Result<J> {
    let compaction = crate::cli::common::open_dataset(loc, opts)?
        .settings()
        .compaction();
    if a.default {
        compaction.reset()?;
    } else if !a.set.is_empty() {
        compaction.set(apply_sets(compaction.get(), &a.set)?)?;
    }
    // a local database has no server policy beneath its own settings
    Ok(serde_json::to_value(
        compaction.status(&CompactionPolicy::default()),
    )?)
}

#[cfg(feature = "auth")]
fn remote(a: &CompactionArgs) -> Result<J> {
    use crate::cli::common::{open_remote_dataset, send_remote_json};
    let (r, ds) = open_remote_dataset(a.server.as_deref(), a.dataset.as_deref(), a.insecure_http)?;
    let path = format!("/api/v1/datasets/{ds}/settings/compaction");
    if a.default {
        send_remote_json(&r, reqwest::Method::DELETE, &path, Some(ds), None)
    } else if !a.set.is_empty() {
        let cur = send_remote_json(&r, reqwest::Method::GET, &path, Some(ds), None)?;
        let own = apply_sets(CompactionSettings::from_json(&cur["own"])?, &a.set)?;
        let body = serde_json::to_value(&own)?;
        send_remote_json(&r, reqwest::Method::PUT, &path, Some(ds), Some(&body))
    } else {
        send_remote_json(&r, reqwest::Method::GET, &path, Some(ds), None)
    }
}

#[cfg(not(feature = "auth"))]
fn remote(_: &CompactionArgs) -> Result<J> {
    crate::cli::common::remote_unavailable()
}

fn print(status: &J, format: &str) -> Result<()> {
    if format == "json" {
        return crate::cli::report::read_stdout(|out| crate::cli::report::line(out, status));
    }
    let m = &status["measures"];
    let p = &status["policy"];
    println!(
        "automatic compaction {}: {}{}",
        if status["enabled"] == true {
            "on"
        } else {
            "off"
        },
        status["state"].as_str().unwrap_or("?"),
        status["trigger"]
            .as_str()
            .map(|t| format!(" ({t})"))
            .unwrap_or_default()
    );
    if let Some(d) = status["deferredDetail"].as_str() {
        println!("waiting: {d}");
    }
    println!(
        "{}: {} base quads, {} delta quads (compacts at {}), write-ahead log {}",
        m["generation"].as_str().unwrap_or("?"),
        m["baseQuads"],
        m["deltaQuads"],
        m["threshold"],
        sparkles::error::human_bytes(m["walBytes"].as_u64().unwrap_or(0))
    );
    let own = status["own"].as_object();
    for k in sparkles::store::SETTING_NAMES {
        let mark = if own.is_some_and(|o| o.contains_key(k)) {
            "  (set on the dataset)"
        } else {
            ""
        };
        println!("  {k} = {}{mark}", p[k]);
    }
    if let Some(last) = status["last"].as_object() {
        println!(
            "last compaction: {} at {}, {:.2} s, writer lock {:.1} ms",
            last.get("outcome").and_then(J::as_str).unwrap_or("?"),
            last.get("finishedAt").and_then(J::as_str).unwrap_or("?"),
            last.get("seconds").and_then(J::as_f64).unwrap_or(0.0),
            last.get("lockMs").and_then(J::as_f64).unwrap_or(0.0)
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use sparkles::store::Store;

    fn args(loc: &std::path::Path, set: &[&str], default: bool) -> CompactionArgs {
        CompactionArgs {
            loc: Some(loc.to_path_buf()),
            set: set.iter().map(|s| s.to_string()).collect(),
            default,
            format: "json".into(),
            server: None,
            dataset: None,
            insecure_http: false,
        }
    }

    #[test]
    fn sets_and_clears_local_settings() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("db");
        drop(Store::open(&db, StoreOptions::default()).unwrap());
        let opts = StoreOptions::default;
        let j = local(&db, &args(&db, &[], false), opts()).unwrap();
        assert_eq!(j["state"], "idle");
        assert_eq!(j["policy"]["deltaRatio"], 0.05);
        print(&j, "text").unwrap();
        let j = local(
            &db,
            &args(&db, &["deltaRatio=0.02", "idleSeconds=60"], false),
            opts(),
        )
        .unwrap();
        assert_eq!(j["own"], json!({"deltaRatio": 0.02, "idleSeconds": 60}));
        assert_eq!(j["policy"]["deltaRatio"], 0.02);
        // kept, and added to
        let j = local(&db, &args(&db, &["enabled=false"], false), opts()).unwrap();
        assert_eq!(
            j["own"],
            json!({"deltaRatio": 0.02, "idleSeconds": 60, "enabled": false})
        );
        assert_eq!(j["state"], "off");
        print(&j, "text").unwrap();
        assert!(local(&db, &args(&db, &["nope=1"], false), opts()).is_err());
        assert!(local(&db, &args(&db, &["deltaRatio"], false), opts()).is_err());
        let j = local(&db, &args(&db, &[], true), opts()).unwrap();
        assert_eq!(j["own"], json!({}));
        assert!(!db.join(sparkles::store::COMPACTION_FILE).exists());
        // not a database: nothing is created
        let none = dir.path().join("none");
        assert!(local(&none, &args(&none, &[], false), opts()).is_err());
        assert!(!none.exists());
    }
}

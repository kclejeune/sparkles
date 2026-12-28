//! `sparkles quota`: the storage quota of a persistent dataset, on a local database
//! directory or on a server: print it, set it, or go back to the server's default.

use anyhow::Result;
use clap::Args;
use serde_json::Value as J;
use sparkles::store::StoreOptions;
use std::path::PathBuf;

#[derive(Args, Debug)]
pub struct QuotaArgs {
    /// Database directory
    #[arg(long, required_unless_present = "server")]
    pub loc: Option<PathBuf>,
    /// Give the dataset this quota, in MiB of its directory on disk (0: unlimited)
    #[arg(long, value_name = "MIB", conflicts_with = "default")]
    pub max_mb: Option<u64>,
    /// Remove the dataset's own quota, so that the server's --max-dataset-mb applies
    #[arg(long)]
    pub default: bool,
    /// text or json
    #[arg(long, default_value = "text", value_parser = crate::cli::report::text_or_json)]
    pub format: String,
    /// A server to ask instead of a local database (with --dataset); changing a quota
    /// there needs server-admin
    #[arg(long, env = "SPARKLES_SERVER")]
    pub server: Option<String>,
    /// The dataset on --server
    #[arg(long, requires = "server")]
    pub dataset: Option<String>,
    /// Allow plain http to a --server other than localhost
    #[arg(long)]
    pub insecure_http: bool,
}

pub fn run(a: QuotaArgs, opts: StoreOptions) -> Result<()> {
    let mut status = match &a.loc {
        Some(loc) => local(loc, &a, opts)?,
        None => remote(&a)?,
    };
    if let Some(object) = status.as_object_mut() {
        object.insert("version".into(), crate::cli::report::VERSION.into());
    }
    print(&status, &a.format)
}

fn local(loc: &std::path::Path, a: &QuotaArgs, opts: StoreOptions) -> Result<J> {
    let quota = crate::cli::common::open_dataset(loc, opts)?
        .settings()
        .quota();
    let status = match (a.max_mb, a.default) {
        (Some(mb), _) => quota.set(mb.saturating_mul(1 << 20))?,
        (None, true) => quota.reset()?,
        (None, false) => quota.get(),
    };
    Ok(serde_json::to_value(status)?)
}

fn remote(a: &QuotaArgs) -> Result<J> {
    let (method, body) = match (a.max_mb, a.default) {
        (Some(mb), _) => ("PUT", Some(serde_json::json!({ "maxMb": mb }))),
        (None, true) => ("DELETE", None),
        (None, false) => ("GET", None),
    };
    crate::cli::common::remote_dataset_json(
        a.server.as_deref(),
        a.dataset.as_deref(),
        a.insecure_http,
        method,
        |ds| format!("/api/v1/datasets/{ds}/settings/quota"),
        body.as_ref(),
    )
}

fn print(status: &J, format: &str) -> Result<()> {
    if format == "json" {
        return crate::cli::report::read_stdout(|out| crate::cli::report::line(out, status));
    }
    let h = |v: &J| match v.as_u64() {
        Some(b) => sparkles::error::human_bytes(b),
        None => "unlimited".to_string(),
    };
    let source = match status["source"].as_str() {
        Some("dataset") => "set on the dataset".to_string(),
        _ => format!("the default ({})", h(&status["defaultMaxBytes"])),
    };
    println!(
        "quota {}, {source}; {} used",
        h(&status["maxBytes"]),
        h(&status["usedBytes"])
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sparkles::store::Store;

    fn args(loc: &std::path::Path, max_mb: Option<u64>, default: bool) -> QuotaArgs {
        QuotaArgs {
            loc: Some(loc.to_path_buf()),
            max_mb,
            default,
            format: "json".into(),
            server: None,
            dataset: None,
            insecure_http: false,
        }
    }

    #[test]
    fn sets_and_clears_a_local_quota() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("db");
        drop(Store::open(&db, StoreOptions::default()).unwrap());
        let opts = StoreOptions::default;
        let j = local(&db, &args(&db, Some(5), false), opts()).unwrap();
        assert_eq!(j["maxBytes"], 5 << 20);
        assert_eq!(j["source"], "dataset");
        let j = local(&db, &args(&db, None, false), opts()).unwrap();
        assert_eq!(j["maxBytes"], 5 << 20);
        print(&j, "text").unwrap();
        let j = local(&db, &args(&db, None, true), opts()).unwrap();
        assert!(j["maxBytes"].is_null() && j["source"] == "default", "{j}");
        // not a database: nothing is created
        let none = dir.path().join("none");
        assert!(local(&none, &args(&none, Some(1), false), opts()).is_err());
        assert!(!none.exists());
    }
}

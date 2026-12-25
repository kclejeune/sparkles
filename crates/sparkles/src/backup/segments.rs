//! The segment tier file (`serve --segment-tier-config`): TOML with snake_case keys that
//! names the bucket which holds the cold ranges of `partitioned` datasets, and the local
//! cache in front of it. It holds no secrets, since credentials are references to
//! environment variables or files, as in the [backup config file](super::config).
//!
//! ```toml
//! version = 1
//! cache_dir = "/var/cache/sparkles/segments"
//! cache_mb = 51200
//!
//! [backend]
//! type = "s3"
//! id = "5b0e6a5c-2f0f-4c37-9d3a-3c8a4c7f7d10"
//! bucket = "kg-segments"
//! prefix = "prod/sparkles"
//! credentials = { source = "file", path = "/run/secrets/sparkles-s3.json" }
//! ```

use super::config::CredentialsToml;
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use sparkles_backup::{RepoConfig, RepoType, S3SegmentBackend, Sse};
use sparkles_core::store::tier::SegmentTier;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use uuid::Uuid;

/// The whole file.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SegmentTierConfig {
    /// 1
    pub version: u32,
    /// `<data>/segment-cache` when absent
    #[serde(default)]
    pub cache_dir: Option<PathBuf>,
    /// The most the cache may hold, in MiB. A query needs room for the largest range it
    /// reads, and for every range it holds at once.
    pub cache_mb: u64,
    /// Datasets whose ranges move at the same time. Each transfer holds one range in
    /// memory.
    #[serde(default = "one")]
    pub max_transfers: usize,
    pub backend: BackendToml,
}

fn one() -> usize {
    1
}

/// `[backend]`
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackendToml {
    #[serde(rename = "type")]
    pub kind: BackendKind,
    /// Names the namespace in every receipt, so it stays the same for the life of the
    /// bucket prefix.
    pub id: Uuid,
    pub bucket: String,
    #[serde(default)]
    pub prefix: Option<String>,
    #[serde(default)]
    pub region: Option<String>,
    #[serde(default)]
    pub endpoint: Option<String>,
    #[serde(default)]
    pub path_style: bool,
    #[serde(default)]
    pub allow_http: bool,
    #[serde(default)]
    pub credentials: Option<CredentialsToml>,
    #[serde(default)]
    pub sse: Option<Sse>,
    #[serde(default)]
    pub kms_key_id: Option<String>,
    /// Requests at the same time, 8 by default.
    #[serde(default)]
    pub max_concurrency: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BackendKind {
    S3,
}

impl SegmentTierConfig {
    /// Read the settings and check them as far as that needs neither the credentials nor
    /// the cache directory, so that a dry run refuses what a start would refuse.
    pub fn parse(text: &str) -> Result<Self> {
        let config: Self = toml::from_str(text)?;
        ensure!(
            config.version == 1,
            "unsupported version {} (expected 1)",
            config.version
        );
        ensure!(
            config.cache_mb > 0 && config.cache_mb <= u64::MAX >> 20,
            "cache_mb must be a positive number of MiB"
        );
        ensure!(config.max_transfers > 0, "max_transfers must be positive");
        if let Some(CredentialsToml::Named { .. }) = config.backend.credentials {
            bail!("credentials: this file defines no named credential sources");
        }
        S3SegmentBackend::validate(config.backend.id, &config.s3()).context("backend")?;
        Ok(config)
    }

    pub fn load(path: &Path) -> Result<Self> {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        Self::parse(&text).with_context(|| path.display().to_string())
    }

    fn s3(&self) -> RepoConfig {
        let b = &self.backend;
        RepoConfig {
            name: "segment-tier".into(),
            kind: RepoType::S3,
            bucket: Some(b.bucket.clone()),
            prefix: b.prefix.clone(),
            region: b.region.clone(),
            endpoint: b.endpoint.clone(),
            path_style: b.path_style,
            allow_http: b.allow_http,
            credentials: b.credentials.clone().map(Into::into).unwrap_or_default(),
            sse: b.sse,
            kms_key_id: b.kms_key_id.clone(),
            conditional_writes: true,
            readonly: false,
            max_concurrency: b.max_concurrency,
            max_upload_bytes_per_sec: None,
            max_download_bytes_per_sec: None,
            path: None,
        }
    }

    /// Check the backend's settings and credentials without contacting the service.
    pub fn backend(&self) -> Result<S3SegmentBackend> {
        Ok(S3SegmentBackend::open(self.backend.id, &self.s3())?)
    }

    /// The directory of the cache, for a server whose data directory is `data`.
    pub fn cache_dir(&self, data: &Path) -> PathBuf {
        self.cache_dir
            .clone()
            .unwrap_or_else(|| data.join("segment-cache"))
    }

    /// Open the cache in front of the backend. The process holds the cache directory
    /// exclusively until the last store that uses it closes.
    pub fn open(&self, data: &Path) -> Result<Arc<SegmentTier>> {
        let backend = Arc::new(self.backend()?);
        let dir = self.cache_dir(data);
        SegmentTier::open(&dir, backend, self.cache_mb << 20)
            .with_context(|| format!("segment cache {}", dir.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = r#"
version = 1
cache_mb = 64

[backend]
type = "s3"
id = "5b0e6a5c-2f0f-4c37-9d3a-3c8a4c7f7d10"
bucket = "segments"
prefix = "prod"
region = "eu-west-1"
credentials = { source = "file", path = KEYS }
"#;

    /// `text` with the path of a credentials file in `dir`, which need not exist.
    fn with_keys(text: &str, dir: &Path) -> String {
        let keys = dir.join("keys.json").display().to_string();
        text.replace("KEYS", &format!("{keys:?}"))
    }

    #[test]
    fn reads_the_file_and_opens_the_cache_without_a_request() {
        let dir = tempfile::tempdir().unwrap();
        let config = SegmentTierConfig::parse(&with_keys(FILE, dir.path())).unwrap();
        assert_eq!(config.max_transfers, 1);
        assert!(config.backend().is_err(), "the credentials file is missing");
        std::fs::write(
            dir.path().join("keys.json"),
            r#"{"accessKeyId":"test-access","secretAccessKey":"test-secret"}"#,
        )
        .unwrap();
        assert_eq!(config.backend().unwrap().location(), "s3://segments/prod");
        let tier = config.open(dir.path()).unwrap();
        let status = tier.status().unwrap();
        assert_eq!(status.backend, config.backend.id);
        assert_eq!(status.capacity_bytes, 64 << 20);
        assert!(dir.path().join("segment-cache/cache.json").is_file());
        assert!(config.open(dir.path()).is_err(), "the cache has one owner");
    }

    #[test]
    fn refuses_unknown_and_impossible_settings() {
        let dir = tempfile::tempdir().unwrap();
        for (from, to) in [
            ("version = 1", "version = 2"),
            ("cache_mb = 64", "cache_mb = 0"),
            ("cache_mb = 64", "cache_mb = 64\nmax_transfers = 0"),
            ("cache_mb = 64", "cache_mb = 64\nsecret = \"x\""),
            ("type = \"s3\"", "type = \"gcs\""),
            ("bucket = \"segments\"\n", ""),
            (
                "{ source = \"file\", path = KEYS }",
                "{ source = \"named\", name = \"minio\" }",
            ),
            (
                "5b0e6a5c-2f0f-4c37-9d3a-3c8a4c7f7d10",
                "00000000-0000-0000-0000-000000000000",
            ),
            ("bucket = \"segments\"", "bucket = \"a/b\""),
            ("path = KEYS", "path = \"keys.json\""),
            ("prefix = \"prod\"", "prefix = \"a/../b\""),
            ("region = \"eu-west-1\"", "region = \"eu.west\""),
            ("region = \"eu-west-1\"", "endpoint = \"minio:9000\""),
        ] {
            let text = FILE.replacen(from, to, 1);
            assert_ne!(text, FILE);
            let text = with_keys(&text, dir.path());
            assert!(SegmentTierConfig::parse(&text).is_err(), "{to}");
        }
    }
}

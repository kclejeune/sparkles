//! The CLI has no access to the server's command line or systemd credentials.
//! Publish only the accepted source kind, fingerprints and configured locations.
//! A leftover secrets.key alone is never evidence that the server uses it.
use super::{AppState, FsPath, SECRETS_KEY_FILE, sealer, sync_dir, write_atomic};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sparkles_backup::{ConfigSource, RepoConfig, RepoType};
use std::collections::BTreeSet;
use std::io::Write;
use zeroize::Zeroizing;

const INVENTORY: &str = "secrets-recovery.json";

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Inventory {
    format: u32,
    key_source: String,
    ring_key_ids: Vec<String>,
    repositories: BTreeSet<String>,
}

fn clean_uri(location: &str) -> Option<String> {
    let mut uri = url::Url::parse(location).ok()?;
    if uri.cannot_be_a_base() {
        return None;
    }
    if uri.has_host() {
        uri.set_password(None).ok()?;
        uri.set_username("").ok()?;
    }
    uri.set_query(None);
    uri.set_fragment(None);
    Some(uri.into())
}

fn repository_uris(repo: &RepoConfig) -> impl Iterator<Item = String> {
    let location = match repo.kind {
        RepoType::Fs => repo
            .path
            .as_deref()
            .and_then(|path| url::Url::from_file_path(path).ok())
            .map(String::from),
        RepoType::Memory => None,
        _ => clean_uri(&repo.location()),
    };
    location
        .into_iter()
        .chain(repo.endpoint.as_deref().and_then(clean_uri))
}

/// Called under the server settings writer guard or before serving requests.
pub fn record_inventory(st: &AppState) -> Result<()> {
    record_next(st, &st.settings.server.sealing, None)
}

pub(crate) fn record_next(
    st: &AppState,
    sealing: &super::Sealing,
    backup: Option<&sparkles::backup::config::ConfigFile>,
) -> Result<()> {
    if st.data_dir.as_os_str().is_empty() {
        return Ok(());
    }

    let file = st.data_dir.join(INVENTORY);
    let inventory = Inventory {
        format: 1,
        key_source: sealing.state.mode.kind().into(),
        ring_key_ids: sealing.ids(),
        repositories: if let Some(config) = backup {
            config
                .configured_repositories()?
                .iter()
                .flat_map(|r| repository_uris(&r.config))
                .collect()
        } else if let Some(b) = &st.backup {
            b.registry
                .repos
                .read()
                .values()
                .filter(|r| r.source == ConfigSource::Config)
                .flat_map(|r| repository_uris(&r.config))
                .collect()
        } else {
            BTreeSet::new()
        },
    };
    if file.try_exists()? {
        let previous = load(&file)?;
        if previous == inventory {
            return Ok(());
        }
    } else if inventory.ring_key_ids.is_empty() && inventory.repositories.is_empty() {
        return Ok(());
    }
    write_atomic(&file, &serde_json::to_vec(&inventory)?, 0o600)?;
    Ok(())
}

fn load(path: &FsPath) -> Result<Inventory> {
    let raw = std::fs::read(path)
        .context("no recovery inventory. Start the server with its sealing key first")?;
    let info: Inventory = serde_json::from_slice(&raw)
        .map_err(|_| anyhow::anyhow!("invalid secrets recovery inventory"))?;
    ensure!(
        info.format == 1,
        "unsupported secrets recovery inventory format {}",
        info.format
    );
    Ok(info)
}

/// Export a new local file only. No catalog lock, provider invocation or network.
pub fn recovery_kit(data: &FsPath, out: &FsPath) -> Result<()> {
    let data = data.canonicalize()?;
    let parent = out
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(FsPath::new("."))
        .canonicalize()?;
    ensure!(
        !parent.starts_with(&data),
        "write the recovery kit outside the data directory"
    );
    let out = parent.join(out.file_name().context("expected an output file")?);
    let file = data.join(INVENTORY);
    let info = load(&file)?;
    let active = info.ring_key_ids.first().context("no active secrets key")?;
    let generated = info.key_source == "generated";
    let local = if generated {
        let key = sealer::generated_bytes(&data.join(SECRETS_KEY_FILE))?;
        ensure!(
            sealer::Sealer::from_key(key.clone()).fingerprint() == *active,
            "the generated key differs from the server inventory"
        );
        let mut hex = Zeroizing::new(String::with_capacity(64));
        for byte in key.iter() {
            use std::fmt::Write;
            write!(hex, "{byte:02x}")?;
        }
        Some(hex)
    } else {
        None
    };
    let datasets: Vec<_> = sparkles::catalog::Catalog::inspect(&data)?
        .into_iter()
        .map(|d| d.name)
        .collect();
    let registry = sparkles::backup::registry::Registry::load(&data.join("backup"), None)?;
    let mut repositories: BTreeSet<_> = info
        .repositories
        .iter()
        .filter_map(|s| clean_uri(s))
        .collect();
    repositories.extend(
        registry
            .repos
            .read()
            .values()
            .flat_map(|r| repository_uris(&r.config)),
    );
    let instructions = if generated {
        "Keep this kit offline. Restore the server backup, then write generatedKeyHex to secrets.key in the restored data directory as the service user with mode 0400 before starting Sparkles."
    } else {
        "Archive every listed key separately with its provider. Restore the server backup and supply the matching --secrets-key source before startup. Keep retired keys until all dependent backups expire."
    };
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Kit<'a> {
        format: u32,
        key_source: &'a str,
        active_key_id: &'a str,
        ring_key_ids: &'a [String],
        datasets: Vec<String>,
        repositories: BTreeSet<String>,
        instructions: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        generated_key_hex: Option<&'a str>,
    }
    let kit = Kit {
        format: 1,
        key_source: &info.key_source,
        active_key_id: active,
        ring_key_ids: &info.ring_key_ids,
        datasets,
        repositories,
        instructions,
        generated_key_hex: local.as_ref().map(|s| s.as_str()),
    };
    let mut tmp = tempfile::NamedTempFile::new_in(&parent)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tmp.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    serde_json::to_writer_pretty(&mut tmp, &kit)?;
    tmp.write_all(b"\n")?;
    tmp.as_file().sync_all()?;
    ensure!(
        load(&file)? == info,
        "sealing configuration changed, retry recovery-kit"
    );
    tmp.persist_noclobber(out)?;
    sync_dir(&parent)?;
    Ok(())
}

#[test]
fn strips_credentials_queries_and_fragments() {
    assert_eq!(
        clean_uri("https://user:p%40ss@host:8080/a?token=hidden#secret").unwrap(),
        "https://host:8080/a"
    );
    assert_eq!(
        clean_uri("s3://name:password@bucket/p?signature=hidden").unwrap(),
        "s3://bucket/p"
    );
    assert_eq!(clean_uri("opaque:user:password@host"), None);
    assert_eq!(clean_uri("bad url"), None);
}

#[test]
fn unknown_inventory_or_substituted_generated_key_cannot_export() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    std::fs::create_dir(&data).unwrap();
    let file = data.join(INVENTORY);
    let out = root.path().join("kit");
    let key = sealer::generate(&data.join(SECRETS_KEY_FILE)).unwrap();
    assert!(recovery_kit(&data, &out).is_err());
    let mut info = Inventory {
        format: 2,
        key_source: "generated".into(),
        ring_key_ids: vec![key.fingerprint()],
        repositories: BTreeSet::new(),
    };
    std::fs::write(&file, serde_json::to_vec(&info).unwrap()).unwrap();
    assert!(
        recovery_kit(&data, &out)
            .unwrap_err()
            .to_string()
            .contains("unsupported")
    );
    info.format = 1;
    info.ring_key_ids = vec!["a".repeat(64)];
    std::fs::write(file, serde_json::to_vec(&info).unwrap()).unwrap();
    assert!(recovery_kit(&data, &out).is_err());
    assert!(!out.exists());
}

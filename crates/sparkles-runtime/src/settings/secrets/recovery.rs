//! The CLI has no access to the server's command line or systemd credentials.
//! Publish only the accepted source kind, fingerprints and configured locations.
//! A leftover secrets.key alone is never evidence that the server uses it.
use super::{AppState, FsPath, SECRETS_KEY_FILE, sealer, sync_dir};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sparkles_backup::{ConfigSource, RepoConfig, RepoType};
use std::collections::BTreeSet;
use std::fs::File;
use std::io::Write;
use std::sync::atomic::Ordering;
use zeroize::Zeroizing;

const INVENTORY: &str = "secrets-recovery.json";
const LOCK: &str = "secrets-recovery.lock";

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

/// The lock stays exclusive until the matching in-memory generation is live.
/// Dropping this guard without completing it leaves a staged inventory unreadable.
#[must_use]
pub(crate) struct PendingInventory(Option<File>);

impl PendingInventory {
    pub(crate) fn complete(self, st: &AppState) -> Result<()> {
        let result = self.finish(&st.data_dir);
        st.settings
            .server
            .sealing
            .state
            .inventory_incomplete
            .store(result.is_err(), Ordering::Release);
        result
    }

    fn finish(self, data: &FsPath) -> Result<()> {
        let Some(gate) = self.0 else {
            return Ok(());
        };
        if gate.metadata()?.len() == 0 {
            return Ok(());
        }
        // The candidate and its directory entry are durable. Only now can
        // the CLI see a clean marker, even if the server exits abruptly.
        gate.set_len(0)?;
        if let Err(error) = gate.sync_all().and_then(|()| sync_dir(data)) {
            gate.set_len(1)?;
            gate.sync_all()?;
            return Err(error.into());
        }
        Ok(())
    }
}

fn mark_incomplete(st: &AppState) {
    st.settings
        .server
        .sealing
        .state
        .inventory_incomplete
        .store(true, Ordering::Release);
}

/// Startup and runtime edits have already installed their keys.
pub fn record_inventory(st: &AppState) -> Result<()> {
    let pending = stage_inventory(st, &st.settings.server.sealing, None)
        .inspect_err(|_| mark_incomplete(st))?;
    pending.complete(st)
}

pub(crate) fn stage_inventory(
    st: &AppState,
    sealing: &super::Sealing,
    backup: Option<&sparkles::backup::config::ConfigFile>,
) -> Result<PendingInventory> {
    if st.data_dir.as_os_str().is_empty() {
        return Ok(PendingInventory(None));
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
    let previous = file.try_exists()?.then(|| load(&file)).transpose()?;
    if previous.is_none() && inventory.ring_key_ids.is_empty() && inventory.repositories.is_empty()
    {
        return Ok(PendingInventory(None));
    }

    // Keep the CLI out from rename through directory sync and the in-memory
    // generation swap. This lock is independent of the catalog lock.
    let mut options = File::options();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let gate = options.open(st.data_dir.join(LOCK))?;
    gate.lock()?;
    let metadata = gate.metadata()?;
    ensure!(
        metadata.is_file() && metadata.len() <= 1,
        "invalid recovery lock"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(
            metadata.nlink() == 1 && metadata.mode() & 0o077 == 0,
            "invalid recovery lock permissions"
        );
    }
    if previous.as_ref() == Some(&inventory) {
        // The bytes may already match after an interrupted directory flush.
        sync_dir(&st.data_dir)?;
        // A previous crash can leave matching bytes with an incomplete
        // marker. Only the caller that publishes this generation may clear it.
        return Ok(PendingInventory(Some(gate)));
    }

    // Allocate the rollback file before changing the name so recovery needs
    // no new blocks if a full filesystem causes the directory sync to fail.
    let stage = |value: &Inventory| -> Result<tempfile::NamedTempFile> {
        let mut tmp = tempfile::NamedTempFile::new_in(&st.data_dir)?;
        serde_json::to_writer(&mut tmp, value)?;
        tmp.as_file().sync_all()?;
        Ok(tmp)
    };
    let rollback = previous.as_ref().map(stage).transpose()?;
    let candidate = stage(&inventory)?;
    // An interrupted publication or failed rollback must fail closed. The
    // lock file is empty only when the CLI may use the inventory.
    gate.set_len(1)?;
    let rename = gate
        .sync_all()
        // A newly created gate must survive a crash before the rename.
        .and_then(|()| sync_dir(&st.data_dir))
        .and_then(|()| candidate.persist(&file).map(drop).map_err(|e| e.error));
    let renamed = rename.is_ok();
    if let Err(error) = rename.and_then(|()| sync_dir(&st.data_dir)) {
        let restore = || -> Result<()> {
            if renamed {
                if let Some(old) = rollback {
                    old.persist(&file)?;
                } else {
                    std::fs::remove_file(&file)?;
                }
                sync_dir(&st.data_dir)?;
            }
            gate.set_len(metadata.len())?;
            gate.sync_all()?;
            Ok(())
        };
        // A rejected reload keeps the live keys. If their inventory cannot
        // be restored, status and rotation must see the same failure as the CLI.
        restore().inspect_err(|_| mark_incomplete(st))?;
        return Err(error.into());
    }
    Ok(PendingInventory(Some(gate)))
}

fn load(path: &FsPath) -> Result<Inventory> {
    let raw = std::fs::read(path).context(
        "no recovery inventory. Reload the server with its sealing key and retry recovery-kit",
    )?;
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
    let lock_inventory = || -> Result<File> {
        let gate = File::open(data.join(LOCK))
            .context("no recovery inventory. Reload the server and retry recovery-kit")?;
        gate.lock_shared()?;
        ensure!(
            gate.metadata()?.len() == 0,
            "incomplete recovery inventory. Reload the server and retry recovery-kit"
        );
        Ok(gate)
    };
    let gate = lock_inventory()?;
    let info = load(&file)?;
    drop(gate);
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
    let _gate = lock_inventory()?;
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
    File::create(data.join(LOCK)).unwrap();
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

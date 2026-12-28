//! Loading is separate from the immutable set used to seal and open values.
//! Only file sources are polled. Other providers resolve once per activation.
use super::{FsPath, PathBuf, Sealing, sealer};
use std::sync::Arc;

pub(super) type Ring = Arc<[sealer::Sealer]>;

#[derive(Clone, Debug, Default)]
pub(super) enum KeySource {
    #[default]
    Plaintext,
    Generated(PathBuf),
    File {
        #[cfg_attr(not(feature = "backup"), allow(dead_code))]
        path: String,
        ring: bool,
    },
    Static(&'static str),
}

impl KeySource {
    pub(super) fn configured(source: &str, data: &FsPath) -> anyhow::Result<Sealing> {
        let kind = match source.split_once(':') {
            Some((kind @ ("file" | "ring-file"), path)) if !path.is_empty() => {
                let Some(resolved) = Sealing::file_path(source)? else {
                    anyhow::bail!("missing sealing file path");
                };
                let file = Self::File {
                    path: resolved
                        .into_os_string()
                        .into_string()
                        .map_err(|_| anyhow::anyhow!("sealing file path is not UTF-8"))?,
                    ring: kind == "ring-file",
                };
                return file.load(data, |_| {});
            }
            Some(("env", _)) => "env",
            Some(("credential", _)) => "credential",
            Some(("command", _)) => "command",
            _ => anyhow::bail!(
                "--secrets-key takes file:PATH, ring-file:PATH, env:VAR, credential:NAME, command:CMD or none"
            ),
        };
        let key = sealer::configured(source, data)?;
        Ok(Sealing::with(Self::Static(kind), Arc::from([key])))
    }

    pub(super) fn kind(&self) -> &'static str {
        match self {
            Self::Plaintext => "none",
            Self::Generated(_) => "generated",
            Self::File { ring: true, .. } => "ring-file",
            Self::File { .. } => "file",
            Self::Static(kind) => kind,
        }
    }

    #[cfg(feature = "backup")]
    fn bytes(&self, data: &FsPath) -> anyhow::Result<zeroize::Zeroizing<Vec<u8>>> {
        use sparkles::backup::keys::{KeyContext, read_sealing_file};
        let Self::File { path, .. } = self else {
            anyhow::bail!("expected a sealing key file")
        };
        read_sealing_file(path, &KeyContext::from_environment(vec![data.to_owned()]))
    }

    #[cfg(feature = "backup")]
    pub(super) fn load(&self, data: &FsPath, observe: impl FnOnce(u64)) -> anyhow::Result<Sealing> {
        use sparkles::backup::keys::decode_key;
        let bytes = self.bytes(data)?;
        // Include malformed inputs. The mount may be swapped back before
        // the caller sees the error, so a second read would lose this event.
        let hash = observation(&bytes);
        observe(hash);
        let loaded = |keys: Ring| {
            let next = Sealing::with(self.clone(), keys);
            *next.state.handled_file.write() = Some(hash);
            Ok(next)
        };
        if matches!(self, Self::File { ring: false, .. }) {
            return loaded(Arc::from([sealer::Sealer::from_key(decode_key(
                &bytes,
                "secrets-key",
            )?)]));
        }

        // Borrow the hex directly from the bounded zeroizing buffer. Never
        // forward a serde diagnostic that could include part of the input.
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Document<'a> {
            format: u32,
            #[serde(borrow)]
            keys: Vec<&'a str>,
        }
        let doc: Document = serde_json::from_slice(&bytes)
            .map_err(|_| anyhow::anyhow!("invalid secrets key ring, expected format and keys"))?;
        anyhow::ensure!(
            doc.format == 1,
            "unsupported secrets key ring format {}, expected 1",
            doc.format
        );
        anyhow::ensure!(
            (1..=16).contains(&doc.keys.len()),
            "expected 1 to 16 secrets keys"
        );
        let mut ids = std::collections::BTreeSet::new();
        let mut keys = Vec::with_capacity(doc.keys.len());
        for hex in doc.keys {
            anyhow::ensure!(
                hex.len() == 64 && hex.as_bytes().iter().all(u8::is_ascii_hexdigit),
                "expected 64 hex digits per secrets key"
            );
            let key = sealer::Sealer::from_key(decode_key(hex.as_bytes(), "secrets-key")?);
            anyhow::ensure!(ids.insert(key.fingerprint()), "duplicate secrets key");
            keys.push(key);
        }
        loaded(keys.into())
    }

    #[cfg(not(feature = "backup"))]
    pub(super) fn load(&self, _: &FsPath, _: impl FnOnce(u64)) -> anyhow::Result<Sealing> {
        anyhow::bail!("--secrets-key needs a build with the backup feature")
    }
}

#[cfg(feature = "backup")]
fn observation(bytes: &[u8]) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new();
    bytes.hash(&mut h);
    h.finish()
}

impl Sealing {
    /// Resolve the same path for loading and watching. Keep the mount symlinks.
    pub fn file_path(source: &str) -> anyhow::Result<Option<PathBuf>> {
        match source.trim().split_once(':') {
            Some(("file", path)) if !path.is_empty() => Ok(Some(std::path::absolute(path)?)),
            Some(("ring-file", path)) => {
                anyhow::ensure!(
                    FsPath::new(path).is_absolute(),
                    "ring file must be absolute"
                );
                Ok(Some(path.into()))
            }
            _ => Ok(None),
        }
    }

    /// Observe only a bounded, permission-checked key input, including after
    /// a mount replacement. An unreadable file is itself a change.
    pub(crate) fn watch_fingerprint(&self, data: &FsPath, handled: bool) -> Option<u64> {
        #[cfg(feature = "backup")]
        {
            // This is the last file actually published or rejected.
            if handled {
                return *self.state.handled_file.read();
            }
            Some(observation(&self.state.mode.bytes(data).ok()?))
        }
        #[cfg(not(feature = "backup"))]
        {
            let _ = (data, handled);
            None
        }
    }

    /// Run under the settings writer guard, before publishing any staged policy.
    pub(crate) fn stage_reload(&self, data: &FsPath) -> anyhow::Result<Self> {
        if !matches!(self.state.mode, KeySource::File { .. }) {
            return Ok(self.clone());
        }
        let mut observed = None;
        let mut load = || -> anyhow::Result<Self> {
            let next = self.state.mode.load(data, |hash| observed = Some(hash))?;
            let dir = data.join(super::SECRETS_DIR);
            Self::scan(&next.state.keys.read(), &dir)?;
            // A previous rotation may have stopped after rename but before
            // directory sync. Do not retire the old keys on that evidence.
            if dir.try_exists()? {
                super::sync_dir(&dir)?;
            }
            Ok(next)
        };
        load().inspect_err(|_| {
            *self.state.handled_file.write() = observed;
            self.state
                .rejected
                .store(true, std::sync::atomic::Ordering::Release)
        })
    }

    pub(crate) fn publish(&self, next: Self) {
        if !Arc::ptr_eq(&self.state, &next.state) {
            *self.state.keys.write() = next.state.keys.read().clone();
            *self.state.handled_file.write() = *next.state.handled_file.read();
            self.state
                .rejected
                .store(false, std::sync::atomic::Ordering::Release);
        }
    }

    pub(crate) fn rejected(&self) -> bool {
        self.state
            .rejected
            .load(std::sync::atomic::Ordering::Acquire)
    }

    /// Authenticate each envelope before replacing any. Keep only stale names.
    fn scan(keys: &[sealer::Sealer], dir: &FsPath) -> anyhow::Result<Vec<String>> {
        let mut stale = Vec::new();
        for name in super::stored_names_strict(dir)? {
            let bytes = std::fs::read(dir.join(&name))?;
            sparkles::formats::secret_version(&bytes)?;
            let index = keys
                .iter()
                .position(|s| sealer::open(s, &name, &bytes).is_some())
                .ok_or_else(|| anyhow::anyhow!("cannot authenticate stored secret"))?;
            if index != 0 {
                stale.push(name);
            }
        }
        Ok(stale)
    }

    pub(super) fn stale_count(&self, dir: &FsPath) -> Option<usize> {
        if !self.sealed() {
            return None;
        }
        Self::scan(&self.state.keys.read(), dir)
            .ok()
            .map(|names| names.len())
    }

    pub(super) fn rotate(&self, dir: &FsPath) -> anyhow::Result<usize> {
        #[cfg(feature = "backup")]
        let _capture = sparkles_backup::run::secrets_guard();
        let keys = self.state.keys.read();
        anyhow::ensure!(!keys.is_empty(), "no active key");
        let stale = Self::scan(&keys, dir)?;
        for name in &stale {
            let path = dir.join(name);
            let value =
                Self::open_using(&keys, name, std::fs::read(&path)?).map_err(anyhow::Error::msg)?;
            super::write_atomic(
                &path,
                &sealer::seal(&keys[0], name, value.as_bytes())?,
                0o600,
            )?;
        }
        if dir.try_exists()? {
            super::sync_dir(dir)?;
        }
        Self::scan(&keys[..1], dir)?;
        Ok(stale.len())
    }

    pub(super) fn ids(&self) -> Vec<String> {
        #[cfg(feature = "backup")]
        return self
            .state
            .keys
            .read()
            .iter()
            .map(sealer::Sealer::fingerprint)
            .collect();
        #[cfg(not(feature = "backup"))]
        Vec::new()
    }
}

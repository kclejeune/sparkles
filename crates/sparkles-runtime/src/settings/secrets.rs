//! The runtime values of model secrets (spec C19 §11.2).
//!
//! A provider names its key with `apiKey.secret`. The declared source of a secret is
//! `--model-secret NAME=env:VAR|file:PATH`, and a server administrator may store a
//! runtime value with `PUT /api/v1/server/secrets/{name}`, which overrides the declared source
//! unless the settings file locks `secrets.NAME`. A runtime value is kept in
//! `<dataDir>/secrets/NAME` with mode 0600, in a directory with mode 0700, and the model
//! configuration reads it as a `file:` source at each request.
//!
//! Each runtime value is sealed (see [`Sealing`]) with the key of `serve --secrets-key
//! SOURCE`, the systemd credential `sparkles-secrets-key`, or a key that the server
//! generates in `<dataDir>/secrets.key` when it first stores a value. Plaintext values
//! found at the start are sealed in place. `--secrets-key none` keeps plaintext files.
//!
//! No route returns a value, and none is logged. The body of a `PUT` is read into a
//! [`SecretValue`], whose `Debug` prints nothing of it, and errors about the body never
//! quote it. `GET /api/v1/server/secrets` reports metadata and verifies the live key inventory.

use super::http::who;
use crate::auth::Principal;
use crate::http::errors::blocking_live;
use crate::http::{AdminBody, ApiResult, blocking, err_body, err_code};
use crate::state::AppState;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Extension, Json, Router};
use parking_lot::RwLock;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;
use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

#[cfg(feature = "backup")]
pub(crate) mod recovery;
mod ring;
#[cfg(feature = "backup")]
pub use recovery::{record_inventory, recovery_kit};
use ring::{KeySource, Ring};

type St = State<Arc<AppState>>;

/// The directory of runtime secrets, in the data directory.
pub const SECRETS_DIR: &str = "secrets";

/// The longest value a secret may hold, in bytes.
const MAX_VALUE: usize = 16 * 1024;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/v1/server/secrets", get(list))
        // Literal paths take precedence for every method, including existing
        // edits to a secret named "rotate".
        .route(
            "/api/v1/server/secrets/rotate",
            post(rotate)
                .put(|st, p, body| put_secret(st, Path("rotate".into()), p, body))
                .delete(|st, p| delete_secret(st, Path("rotate".into()), p)),
        )
        .route(
            "/api/v1/server/secrets/{name}",
            put(put_secret).delete(delete_secret),
        )
}

/// A secret's value, read from a request body. Its `Debug` prints nothing of it, it has
/// no `Display` and no `Serialize`, so it can reach neither a log line nor an answer.
pub struct SecretValue(String);

impl std::fmt::Debug for SecretValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SecretValue([redacted])")
    }
}

impl SecretValue {
    /// The value of a `PUT` body `{"value": "..."}`. The error never quotes the body.
    pub fn from_body(body: &[u8]) -> Result<SecretValue, String> {
        const SHAPE: &str = "the body must be {\"value\": \"...\"} with the key as a string";
        let v: Value = serde_json::from_slice(body).map_err(|_| SHAPE.to_string())?;
        let Value::Object(mut m) = v else {
            return Err(SHAPE.into());
        };
        if m.len() != 1 {
            return Err(SHAPE.into());
        }
        let Some(Value::String(s)) = m.remove("value") else {
            return Err(SHAPE.into());
        };
        let t = s.trim();
        if t.is_empty() {
            return Err("the value is empty".into());
        }
        if t.len() > MAX_VALUE {
            return Err(format!("the value is longer than {MAX_VALUE} bytes"));
        }
        if t.chars().any(char::is_control) {
            return Err("the value holds a control character, such as a line break".into());
        }
        if t.starts_with(SEALED_MARK) {
            return Err("the value looks like a sealed secret file".into());
        }
        Ok(SecretValue(t.to_string()))
    }

    fn bytes(&self) -> &[u8] {
        self.0.as_bytes()
    }
}

/// The start of a sealed value, as `sparkles_backup::SEALED_SECRET_PREFIX` writes it. A
/// build without the `backup` feature still recognizes sealed files.
const SEALED_MARK: &str = sparkles::formats::SEALED_SECRET_FAMILY;

fn is_sealed(bytes: &[u8]) -> bool {
    bytes.starts_with(SEALED_MARK.as_bytes())
}

/// The file in the data directory that holds a key the server generated. Server backups
/// leave it out, so that the sealed values they hold do not open without the key.
pub const SECRETS_KEY_FILE: &str = "secrets.key";

/// The systemd credential that holds the secrets key when `--secrets-key` is absent.
pub const SECRETS_KEY_CREDENTIAL: &str = "sparkles-secrets-key";

/// The sealer of the backup crate, or an empty stand-in in a build without it.
#[cfg(feature = "backup")]
mod sealer {
    use anyhow::Context as _;
    pub use sparkles_backup::SecretSealer as Sealer;
    use std::path::Path;
    use zeroize::Zeroizing;

    pub fn seal(s: &Sealer, name: &str, value: &[u8]) -> std::io::Result<Vec<u8>> {
        s.seal(name, value).map_err(std::io::Error::other)
    }

    pub fn open(s: &Sealer, name: &str, stored: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
        s.open(name, stored).ok()
    }

    pub fn memory(s: &Sealer) -> &'static str {
        s.key_memory().as_str()
    }

    /// The key of `--secrets-key SOURCE`, read once. See [`super::Sealing::start`].
    pub fn configured(source: &str, data_dir: &Path) -> anyhow::Result<Sealer> {
        use sparkles::backup::config::{KeyInput, KeySource, RepositoryEncryption};
        use sparkles::backup::keys::{KeyContext, read_key};
        let bad = || {
            anyhow::anyhow!(
                "--secrets-key takes file:PATH, ring-file:PATH, env:VAR, credential:NAME, command:CMD or none"
            )
        };
        let (kind, rest) = source.split_once(':').ok_or_else(bad)?;
        if rest.is_empty() {
            return Err(bad());
        }
        let key = match kind {
            "env" => KeySource::Env { var: rest.into() },
            "credential" => KeySource::Credential { name: rest.into() },
            "command" => KeySource::Command {
                argv: if rest.trim_start().starts_with('[') {
                    serde_json::from_str(rest).map_err(|_| {
                        anyhow::anyhow!(
                            "--secrets-key command:[...] must be a JSON array of strings"
                        )
                    })?
                } else {
                    rest.split_whitespace().map(str::to_string).collect()
                },
                timeout_secs: 10,
            },
            _ => return Err(bad()),
        };
        let settings = RepositoryEncryption {
            keys: vec![KeyInput {
                label: "secrets-key".into(),
                key: key.clone(),
            }],
            single_key_ok: true,
            ..Default::default()
        };
        settings
            .validate()
            .map_err(|e| anyhow::anyhow!("--secrets-key: {e}"))?;
        let context = KeyContext::from_environment(vec![data_dir.to_path_buf()]);
        let ctl = sparkles_backup::Ctl::with_cancel(Default::default());
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let key = rt
            .block_on(read_key(&key, "secrets-key", &context, &ctl))
            .map_err(|e| anyhow::anyhow!("--secrets-key: {e}"))?;
        Ok(Sealer::from_key(key))
    }

    /// The key in `path`, a file the server generated. It must be a regular file that
    /// only its owner can read, owned by the user the server runs as or by root.
    pub fn read_file(path: &Path) -> anyhow::Result<Sealer> {
        Ok(Sealer::from_key(generated_bytes(path)?))
    }

    pub(super) fn generated_bytes(path: &Path) -> anyhow::Result<Zeroizing<[u8; 32]>> {
        use std::io::Read as _;
        let shown = path.display();
        let mut o = std::fs::OpenOptions::new();
        o.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let f = o
            .open(path)
            .with_context(|| format!("cannot open the secrets key {shown}"))?;
        let md = f.metadata()?;
        if !md.is_file() || md.len() > 4096 {
            anyhow::bail!("the secrets key {shown} must be a regular file of at most 4096 bytes");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            if md.permissions().mode() & 0o077 != 0 {
                anyhow::bail!(
                    "the secrets key {shown} must not be readable by its group or by others (chmod 0400)"
                );
            }
            let me = rustix::process::geteuid().as_raw();
            if md.uid() != me && md.uid() != 0 {
                anyhow::bail!(
                    "the secrets key {shown} must belong to the user the server runs as, or to root"
                );
            }
        }
        // Allocate the entire bounded read before any key bytes can enter the Vec.
        let mut bytes = Zeroizing::new(Vec::with_capacity(4097));
        #[cfg(test)]
        KEY_READ_CAPACITY.with(|capacity| capacity.set(Some(bytes.capacity())));
        f.take(4097)
            .read_to_end(&mut bytes)
            .with_context(|| format!("cannot read the secrets key {shown}"))?;
        anyhow::ensure!(bytes.len() <= 4096, "secrets key exceeds 4096 bytes");
        sparkles::backup::keys::decode_key(&bytes, SECRETS_KEY_LABEL)
            .map_err(|e| anyhow::anyhow!("{e} ({shown})"))
    }

    #[cfg(test)]
    thread_local! {
        // Observe only owned Vec metadata immediately before the actual file read.
        pub(super) static KEY_READ_CAPACITY: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
    }

    const SECRETS_KEY_LABEL: &str = super::SECRETS_KEY_FILE;

    /// Generate a key and write it to `path` with mode 0400, as 64 hexadecimal digits.
    /// The data directory must belong to the user the server runs as. The file appears
    /// whole or not at all, and an existing file is never replaced.
    pub fn generate(path: &Path) -> std::io::Result<Sealer> {
        use std::io::Write as _;
        let dir = path.parent().unwrap_or(Path::new("."));
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let me = rustix::process::geteuid().as_raw();
            if std::fs::metadata(dir)?.uid() != me {
                return Err(std::io::Error::other(format!(
                    "the data directory {} belongs to another user, so the server does not keep a key in it: change its owner to the user the server runs as, start it with --secrets-key SOURCE, or start it with --secrets-key none to keep the values as plaintext",
                    dir.display()
                )));
            }
        }
        let key = Sealer::generate_key().map_err(std::io::Error::other)?;
        let mut text = Zeroizing::new(String::with_capacity(65));
        for b in key.iter() {
            text.push(char::from_digit(u32::from(b >> 4), 16).unwrap_or('0'));
            text.push(char::from_digit(u32::from(b & 15), 16).unwrap_or('0'));
        }
        text.push('\n');
        let tmp = dir.join(format!(
            ".{}.{}.tmp",
            super::SECRETS_KEY_FILE,
            std::process::id()
        ));
        let _ = std::fs::remove_file(&tmp);
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.mode(0o400);
        }
        let written = (|| {
            let mut f = o.open(&tmp)?;
            // the umask may have reduced the mode that the file was made with
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                f.set_permissions(std::fs::Permissions::from_mode(0o400))?;
            }
            f.write_all(text.as_bytes())?;
            f.sync_all()?;
            drop(f);
            // a link fails when the name exists, where a rename would replace it
            std::fs::hard_link(&tmp, path)
        })();
        let _ = std::fs::remove_file(&tmp);
        written?;
        // the name must survive a crash before any value is sealed with the key
        if let Err(e) = super::sync_dir(dir) {
            let _ = std::fs::remove_file(path);
            return Err(std::io::Error::other(format!(
                "cannot make the secrets key {} durable: {e}",
                path.display()
            )));
        }
        Ok(Sealer::from_key(key))
    }
}

#[cfg(not(feature = "backup"))]
mod sealer {
    use std::path::Path;

    /// A build without the `backup` feature never makes a sealer: every constructor
    /// below fails.
    #[derive(Clone, Debug)]
    #[allow(dead_code)]
    pub struct Sealer(());

    pub fn seal(_: &Sealer, _: &str, _: &[u8]) -> std::io::Result<Vec<u8>> {
        Err(std::io::Error::other(
            "sealed secrets need a build with the backup feature",
        ))
    }

    pub fn open(_: &Sealer, _: &str, _: &[u8]) -> Option<Vec<u8>> {
        None
    }

    pub fn memory(_: &Sealer) -> &'static str {
        "heap"
    }

    pub fn configured(_: &str, _: &Path) -> anyhow::Result<Sealer> {
        anyhow::bail!("--secrets-key needs a build with the backup feature")
    }

    pub fn read_file(_: &Path) -> anyhow::Result<Sealer> {
        anyhow::bail!("sealed secrets need a build with the backup feature")
    }

    pub fn generate(_: &Path) -> std::io::Result<Sealer> {
        Err(std::io::Error::other(
            "sealed secrets need a build with the backup feature",
        ))
    }
}

#[derive(Debug, Default)]
struct SealingState {
    mode: KeySource,
    keys: RwLock<Ring>,
    handled_file: RwLock<Option<u64>>,
    inventory_incomplete: std::sync::atomic::AtomicBool,
    rejected: std::sync::atomic::AtomicBool,
}

/// How runtime values are kept: sealed with a key, which by default the server generates
/// in its data directory, or as plaintext files with mode 0600 with `--secrets-key none`.
/// Clones share the key, so a key generated for one request serves every reader.
#[derive(Clone, Debug, Default)]
pub struct Sealing {
    state: Arc<SealingState>,
}

fn kit_command(dir: &FsPath) -> String {
    let dir = dir.to_string_lossy().replace('\'', "'\\''");
    format!("sparkles secrets recovery-kit --data-dir '{dir}' --out FILE")
}

fn warn_generated(path: &FsPath, _key: &sealer::Sealer) {
    #[cfg(feature = "backup")]
    tracing::warn!(target: "sparkles::settings::secrets", fingerprint = %_key.fingerprint(),
        "Back up the generated sealing key separately. Run {}", kit_command(path.parent().unwrap_or(FsPath::new("."))));
    #[cfg(not(feature = "backup"))]
    let _ = path;
}

impl Sealing {
    /// Load the initial keys before the server runtime starts. File sources
    /// participate in subsequent configuration reloads.
    ///
    /// `SOURCE` is `file:PATH`, `ring-file:PATH`, `env:VAR`, `credential:NAME` (in
    /// `$CREDENTIALS_DIRECTORY`) or `command:CMD`, where `CMD` is a JSON argv array or an
    /// absolute program and its arguments split at spaces, run without a shell. The key
    /// is 32 bytes, as 64 hexadecimal digits, base64 or raw bytes, like a backup
    /// repository key. A key file may not lie in `data_dir`. `none` keeps values as
    /// plaintext.
    ///
    /// Without `SOURCE`, the key is the systemd credential `sparkles-secrets-key` when
    /// there is one, then `<data_dir>/secrets.key`. When neither exists, the server
    /// generates `secrets.key` when it first stores a value.
    pub fn start(source: Option<&str>, data_dir: &FsPath) -> anyhow::Result<Sealing> {
        let configured = |source: &str| KeySource::configured(source, data_dir);
        match source.map(str::trim) {
            Some("none") => return Ok(Sealing::default()),
            Some(source) => return configured(source),
            None => {}
        }
        if data_dir.as_os_str().is_empty() || !cfg!(feature = "backup") {
            return Ok(Sealing::default());
        }
        if let Some(creds) = std::env::var_os("CREDENTIALS_DIRECTORY")
            && FsPath::new(&creds).join(SECRETS_KEY_CREDENTIAL).is_file()
        {
            return configured(&format!("credential:{SECRETS_KEY_CREDENTIAL}"));
        }
        let path = data_dir.join(SECRETS_KEY_FILE);
        let sealer = match std::fs::symlink_metadata(&path) {
            Ok(_) => {
                let loaded = sealer::read_file(&path)?;
                sync_dir(data_dir).map_err(|e| {
                    anyhow::anyhow!(
                        "cannot make the loaded generated key {} durable: {e}",
                        path.display()
                    )
                })?;
                warn_generated(&path, &loaded);
                Some(loaded)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => anyhow::bail!("cannot read the secrets key {}: {e}", path.display()),
        };
        Ok(Sealing::with(
            KeySource::Generated(path),
            sealer.into_iter().collect(),
        ))
    }

    fn with(mode: KeySource, keys: Ring) -> Sealing {
        Sealing {
            state: Arc::new(SealingState {
                mode,
                keys: RwLock::new(keys),
                handled_file: Default::default(),
                inventory_incomplete: Default::default(),
                rejected: Default::default(),
            }),
        }
    }

    fn inventory_incomplete(&self) -> bool {
        self.state
            .inventory_incomplete
            .load(std::sync::atomic::Ordering::Acquire)
    }

    fn primary_only(&self) -> Self {
        Self::with(
            self.state.mode.clone(),
            self.state
                .keys
                .read()
                .first()
                .cloned()
                .into_iter()
                .collect(),
        )
    }

    /// `"sealed"` when values are sealed, else `"plaintext"`.
    pub fn storage(&self) -> &'static str {
        if self.sealed() { "sealed" } else { "plaintext" }
    }

    /// Whether stored values are sealed, or will be once a key is generated.
    pub fn sealed(&self) -> bool {
        !matches!(self.state.mode, KeySource::Plaintext)
    }

    /// `"configured"` for `--secrets-key` or the systemd credential, `"generated"` for
    /// `<dataDir>/secrets.key`, and `None` for plaintext values.
    pub fn key_source(&self) -> Option<&'static str> {
        match self.state.mode {
            KeySource::Plaintext => None,
            KeySource::File { .. } | KeySource::Static(_) => Some("configured"),
            KeySource::Generated(_) => Some("generated"),
        }
    }

    /// `"locked"` or `"heap"`, where the key is kept, once there is a key.
    pub fn key_memory(&self) -> Option<&'static str> {
        self.state.keys.read().first().map(sealer::memory)
    }

    #[cfg(feature = "backup")]
    pub(crate) fn backup_keys(&self) -> Vec<sparkles_backup::SecretSealer> {
        self.state.keys.read().to_vec()
    }

    /// The sealer for a write: the key that was read, or a key generated now in the data
    /// directory. `None` for plaintext values.
    fn sealer_for_write(&self) -> std::io::Result<Option<sealer::Sealer>> {
        let path = match &self.state.mode {
            KeySource::Plaintext => return Ok(None),
            KeySource::File { .. } | KeySource::Static(_) => {
                return Ok(self.state.keys.read().first().cloned());
            }
            KeySource::Generated(path) => path,
        };
        if let Some(s) = self.state.keys.read().first().cloned() {
            return Ok(Some(s));
        }
        let mut slot = self.state.keys.write();
        if let Some(s) = slot.first().cloned() {
            return Ok(Some(s));
        }
        let s = sealer::generate(path)?;
        tracing::info!(
            target: "sparkles::settings::secrets",
            "generated the secrets key {} for the runtime secrets of this data directory",
            path.display()
        );
        self.state
            .inventory_incomplete
            .store(true, std::sync::atomic::Ordering::Release);
        warn_generated(path, &s);
        *slot = Arc::from([s.clone()]);
        Ok(Some(s))
    }

    /// Store `value` as the runtime value of `name` in `dir`, sealed unless the server
    /// keeps plaintext values.
    pub fn write(&self, dir: &FsPath, name: &str, value: &[u8]) -> std::io::Result<()> {
        match self.sealer_for_write()? {
            Some(s) => write_atomic(&dir.join(name), &sealer::seal(&s, name, value)?, 0o600),
            None => write_atomic(&dir.join(name), value, 0o600),
        }
    }

    /// The value in `stored` of the secret `name`, opened when it is sealed. The error
    /// never holds the value.
    fn open(&self, name: &str, stored: Vec<u8>) -> Result<Plain, String> {
        Self::open_using(&self.state.keys.read(), name, stored)
    }

    fn open_using(keys: &[sealer::Sealer], name: &str, stored: Vec<u8>) -> Result<Plain, String> {
        sparkles::formats::secret_version(&stored)
            .map_err(|e| format!("cannot open secret {name}: {e}"))?;
        if !is_sealed(&stored) {
            #[cfg(feature = "backup")]
            let stored = zeroize::Zeroizing::new(stored);
            return std::str::from_utf8(&stored)
                .map(|v| plain(v.to_owned()))
                .map_err(|_| format!("the stored value of secret {name:?} is not text"));
        }
        if keys.is_empty() {
            return Err(format!(
                "the stored value of secret {name:?} is sealed, and the server has no secrets key"
            ));
        };
        let opened = keys
            .iter()
            .find_map(|s| sealer::open(s, name, &stored))
            .ok_or_else(|| {
                format!("the stored value of secret {name:?} does not open with the secrets key")
            })?;
        std::str::from_utf8(&opened)
            .map(|v| plain(v.to_owned()))
            .map_err(|_| format!("the stored value of secret {name:?} is not text"))
    }

    /// The runtime value of `name` in the file `path`, trimmed.
    pub fn read(&self, path: &FsPath, name: &str) -> Result<String, String> {
        let keys = self.state.keys.read();
        let bytes = std::fs::read(path)
            .map_err(|_| format!("the stored value of secret {name:?} cannot be read"))?;
        Self::open_using(&keys, name, bytes).map(|v| v.trim().to_string())
    }

    /// Every runtime value in `dir`, opened. A value that does not open stops it, with
    /// the names of all such values.
    fn open_all(&self, dir: &FsPath) -> anyhow::Result<Vec<Opened>> {
        self.open_all_with(dir, None)
    }

    /// Like [`Sealing::open_all`], and a sealed value that does not open with this key
    /// may open with `next`, the key of a `rekey` that stopped partway. The server only uses the active ring.
    fn open_all_with(&self, dir: &FsPath, next: Option<&Sealing>) -> anyhow::Result<Vec<Opened>> {
        let mut out = Vec::new();
        let mut failed = Vec::new();
        #[cfg(test)]
        SCAN_PHASE.with(|phase| phase.set(ScanPhase::Open));
        for name in stored_names_strict(dir)? {
            let bytes = std::fs::read(dir.join(&name))
                .map_err(|e| anyhow::anyhow!("cannot read secret {name}: {e}"))?;
            // Refuse unsupported envelopes before authentication fallback can hide
            // the version error as an ordinary wrong-key failure.
            sparkles::formats::secret_version(&bytes)
                .map_err(|e| anyhow::anyhow!("cannot open secret {name}: {e}"))?;
            let was_sealed = is_sealed(&bytes);
            let kept = (was_sealed && next.is_some()).then(|| bytes.clone());
            let (held, value) = match self.open(&name, bytes) {
                Ok(v) => (
                    if was_sealed {
                        Held::Current
                    } else {
                        Held::Plain
                    },
                    v,
                ),
                Err(_) => match next.zip(kept).map(|(n, b)| n.open(&name, b)) {
                    Some(Ok(v)) => (Held::Next, v),
                    _ => {
                        failed.push(name);
                        continue;
                    }
                },
            };
            out.push(Opened { name, held, value });
        }
        if failed.is_empty() {
            return Ok(out);
        }
        let names = failed.join(", ");
        let shown = dir.display();
        let has_key = !self.state.keys.read().is_empty();
        match &self.state.mode {
            KeySource::File { .. } | KeySource::Static(_) => anyhow::bail!(
                "the secrets key does not open the stored secrets {names} in {shown}: it is not the key they were sealed with, or a file was changed or renamed. If a sparkles secrets rekey was interrupted, run the same command again to finish it."
            ),
            KeySource::Generated(path) if has_key => anyhow::bail!(
                "the secrets key {} does not open the stored secrets {names} in {shown}: it is not the key they were sealed with, or a file was changed or renamed. Start the server with --secrets-key and the key they were sealed with. If a sparkles secrets rekey was interrupted, run the same command again to finish it.",
                path.display()
            ),
            KeySource::Generated(path) => anyhow::bail!(
                "the stored secrets {names} in {shown} are sealed, and there is no {}: start the server with --secrets-key and the key they were sealed with, or put the key file back",
                path.display()
            ),
            KeySource::Plaintext if !cfg!(feature = "backup") => anyhow::bail!(
                "the stored secrets {names} in {shown} are sealed, and this build has no backup feature to open them: use a build with it, and run sparkles secrets unseal there to go back to plaintext"
            ),
            KeySource::Plaintext => anyhow::bail!(
                "the stored secrets {names} in {shown} are sealed: start the server with --secrets-key and the key they were sealed with"
            ),
        }
    }

    /// Check the runtime values in `dir` at the start. Every sealed value must open,
    /// so a wrong key, a changed file or a file renamed to another secret stops the
    /// start. Unless the server keeps plaintext values, each plaintext value is sealed in
    /// place, with a generated key when there is no other.
    pub fn prepare(&self, dir: &FsPath) -> anyhow::Result<()> {
        remove_stale_temps(dir, is_secret_temp);
        if let Some(data) = dir.parent() {
            remove_stale_temps(data, is_key_temp);
        }
        let mut migrated = 0usize;
        for o in self.open_all(dir)? {
            if o.held == Held::Plain && self.sealed() {
                let name = &o.name;
                self.write(dir, name, o.value.trim().as_bytes())
                    .map_err(|e| anyhow::anyhow!("cannot seal secret {name}: {e}"))?;
                migrated += 1;
            }
        }
        if migrated > 0 {
            tracing::info!(target: "sparkles::settings::secrets", "sealed {migrated} plaintext runtime secret(s) with the secrets key");
        }
        Ok(())
    }
}

/// How an opened value was kept.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Held {
    /// A plaintext file.
    Plain,
    /// Sealed, and opened with the current key.
    Current,
    /// Sealed, and opened only with the target key of a `rekey` that stopped partway.
    Next,
}

/// An opened value is zeroed when dropped, in a build that has `zeroize`.
#[cfg(feature = "backup")]
type Plain = zeroize::Zeroizing<String>;
#[cfg(not(feature = "backup"))]
type Plain = String;

fn plain(s: String) -> Plain {
    #[cfg(feature = "backup")]
    return zeroize::Zeroizing::new(s);
    #[cfg(not(feature = "backup"))]
    return s;
}

struct Opened {
    name: String,
    held: Held,
    value: Plain,
}

/// What an offline change to the stored values did.
#[derive(Debug)]
pub struct Offline {
    /// The values written.
    pub values: usize,
    /// The values that an earlier, interrupted `rekey` had sealed with the new key.
    pub already: usize,
    /// Kept for compatibility. Rekey retains the generated key and returns `None`.
    pub removed_key: Option<PathBuf>,
}

/// The stored values of a stopped server's data directory, opened, with its catalog
/// lock held until this is dropped.
struct OfflineValues {
    _lock: sparkles::store::ProcessLock,
    current: Sealing,
    dir: PathBuf,
    values: Vec<Opened>,
}

/// Take the catalog lock of the stopped server's data directory `data`.
fn lock_data(data: &FsPath) -> anyhow::Result<sparkles::store::ProcessLock> {
    if !data.is_dir() {
        anyhow::bail!("{} is not a data directory", data.display());
    }
    sparkles::catalog::lock_data_dir(data)
        .map_err(|e| anyhow::anyhow!("{e}: stop the server that uses {} first", data.display()))
}

/// Open every stored value of `data` with the key that `serve` would use (`source` as
/// for `--secrets-key`), holding `lock`. A value that opens only with `next` is
/// `Held::Next`.
fn offline_values(
    lock: sparkles::store::ProcessLock,
    data: &FsPath,
    source: Option<&str>,
    next: Option<&Sealing>,
) -> anyhow::Result<OfflineValues> {
    let current = Sealing::start(source, data)?;
    let dir = data.join(SECRETS_DIR);
    let values = current.open_all_with(&dir, next)?;
    Ok(OfflineValues {
        _lock: lock,
        current,
        dir,
        values,
    })
}

/// `sparkles secrets unseal --data DIR`: write every stored value of a stopped server
/// back as a plaintext file with mode 0600, for a release that does not seal them. The
/// key file stays, so a later start of a sealing release seals them again with it.
pub fn unseal(data: &FsPath, source: Option<&str>) -> anyhow::Result<Offline> {
    let lock = lock_data(data)?;
    remove_stale_temps(data, is_key_temp);
    remove_stale_temps(&data.join(SECRETS_DIR), is_secret_temp);
    let opened = offline_values(lock, data, source, None)?;
    let dir = &opened.dir;
    let mut n = 0;
    for o in &opened.values {
        if o.held == Held::Current {
            write_atomic(&dir.join(&o.name), o.value.trim().as_bytes(), 0o600)
                .map_err(|e| anyhow::anyhow!("cannot write secret {}: {e}", o.name))?;
            n += 1;
        }
    }
    Ok(Offline {
        values: n,
        already: 0,
        removed_key: None,
    })
}

/// `sparkles secrets rekey --data DIR --new-key SOURCE`: seal every stored value of a
/// stopped server again under the key of `new_key`. Every value is opened before any is
/// written. A value that an earlier, interrupted run sealed with the new key is kept,
/// so running the same command again finishes it. Every migration keeps the
/// generated key for historical backups.
pub fn rekey(data: &FsPath, source: Option<&str>, new_key: &str) -> anyhow::Result<Offline> {
    if new_key.trim() == "none" {
        anyhow::bail!("--new-key none would keep no key: use sparkles secrets unseal");
    }
    // the lock comes first, so that a running server is refused before any key is read
    let lock = lock_data(data)?;
    remove_stale_temps(&data.join(SECRETS_DIR), is_secret_temp);
    let new = Sealing::start(Some(new_key), data)?;
    // A retired key must never satisfy the completion check of a retry.
    let new = new.primary_only();
    let dir = data.join(SECRETS_DIR);
    let has_dir = match std::fs::symlink_metadata(&dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => anyhow::bail!("cannot inspect {}: {e}", dir.display()),
        Ok(_) => {
            // Follow an existing symlink, but never treat a dangling one as absent.
            let md = std::fs::metadata(&dir)
                .map_err(|e| anyhow::anyhow!("cannot inspect {}: {e}", dir.display()))?;
            if !md.is_dir() {
                anyhow::bail!("{} is not a secrets directory", dir.display());
            }
            true
        }
    };
    let opened = offline_values(lock, data, source, Some(&new))?;
    let dir = &opened.dir;
    let mut written = 0usize;
    let mut already = 0usize;
    for o in &opened.values {
        if o.held == Held::Next {
            already += 1;
            continue;
        }
        new.write(dir, &o.name, o.value.trim().as_bytes())
            .map_err(|e| {
                anyhow::anyhow!(
                    "cannot seal secret {}: {e}. The secrets before it are sealed with the new key and the others with the old one: run the same sparkles secrets rekey command again to finish",
                    o.name
                )
            })?;
        written += 1;
    }
    // Every file must open with the new primary before reporting success.
    let mut unsealed = Vec::new();
    #[cfg(test)]
    SCAN_PHASE.with(|phase| phase.set(ScanPhase::Verify));
    let names = stored_names_strict(dir).map_err(|e| {
        e.context("cannot verify runtime secrets; no key was removed: run the same sparkles secrets rekey command again")
    })?;
    for name in names {
        let ok = std::fs::read(dir.join(&name))
            .ok()
            .is_some_and(|b| is_sealed(&b) && new.open(&name, b).is_ok());
        if !ok {
            unsealed.push(name);
        }
    }
    if !unsealed.is_empty() {
        anyhow::bail!(
            "the stored secrets {} in {} do not open with the new key after the rekey; no key was removed: run the same sparkles secrets rekey command again",
            unsealed.join(", "),
            dir.display()
        );
    }
    if has_dir {
        sync_dir(dir).map_err(|e| anyhow::anyhow!("cannot flush {}: {e}", dir.display()))?;
    }
    // Live verification cannot establish that historical backups have expired.
    if matches!(opened.current.state.mode, KeySource::Generated(_)) {
        remove_stale_temps(data, is_key_temp);
        #[cfg(test)]
        let previous_phase = SYNC_PHASE.with(|phase| phase.replace(SyncPhase::RekeyFinal));
        let synced = sync_dir(data);
        #[cfg(test)]
        SYNC_PHASE.with(|phase| phase.set(previous_phase));
        synced.map_err(|e| anyhow::anyhow!("cannot flush {}: {e}", data.display()))?;
    }
    Ok(Offline {
        values: written,
        already,
        removed_key: None,
    })
}

#[cfg(test)]
thread_local! {
    /// Makes [`sync_dir`] fail on this thread, to test the paths that must report it.
    pub static FAIL_DIR_SYNC: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static DIR_SYNC_PROBE: std::cell::RefCell<Option<SyncObservation>> = const { std::cell::RefCell::new(None) };
    static SYNC_PHASE: std::cell::Cell<SyncPhase> = const { std::cell::Cell::new(SyncPhase::Other) };
    static SCAN_PHASE: std::cell::Cell<ScanPhase> = const { std::cell::Cell::new(ScanPhase::Open) };
    static SCAN_FAULT: std::cell::Cell<Option<(ScanPhase, ScanPoint)>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
struct SyncObservation {
    path: PathBuf,
    fail_on: std::ops::Range<usize>,
    calls: usize,
    phase: Option<SyncPhase>,
}

#[cfg(test)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum SyncPhase {
    Other,
    RekeyFinal,
}

#[cfg(test)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum ScanPhase {
    Open,
    Verify,
}

#[cfg(test)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum ScanPoint {
    Directory,
    Entry(usize),
    Metadata,
}

#[cfg(test)]
fn scan_check(point: ScanPoint) -> std::io::Result<()> {
    if SCAN_FAULT.with(|fault| fault.get()) == Some((SCAN_PHASE.with(|phase| phase.get()), point)) {
        Err(std::io::Error::other("injected secret enumeration failure"))
    } else {
        Ok(())
    }
}

/// Flush the directory `dir`, so that the names made or removed in it survive a crash.
pub fn sync_dir(dir: &FsPath) -> std::io::Result<()> {
    #[cfg(test)]
    if FAIL_DIR_SYNC.with(|f| f.get()) {
        return Err(std::io::Error::other("injected directory sync failure"));
    }
    #[cfg(test)]
    DIR_SYNC_PROBE.with(|slot| {
        if let Some(probe) = slot.borrow_mut().as_mut()
            && probe.path == dir
            && probe
                .phase
                .is_none_or(|expected| SYNC_PHASE.with(|actual| actual.get()) == expected)
        {
            probe.calls += 1;
            if probe.fail_on.contains(&probe.calls) {
                return Err(std::io::Error::other(
                    "injected targeted directory sync failure",
                ));
            }
        }
        Ok(())
    })?;
    #[cfg(unix)]
    std::fs::File::open(dir)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

/// Remove the files in `dir` whose names `matches`, which a write that crashed left
/// behind. A directory is never removed. Errors are ignored, and only the count is
/// logged. Only a start or an offline command calls this, under the catalog lock, since
/// a request handler's write may own a temporary file.
fn remove_stale_temps(dir: &FsPath, matches: impl Fn(&str) -> bool) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut removed = 0usize;
    for e in rd.flatten() {
        let Some(name) = e.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if !matches(&name) {
            continue;
        }
        let Ok(kind) = e.file_type() else {
            continue;
        };
        if !kind.is_dir() && std::fs::remove_file(e.path()).is_ok() {
            removed += 1;
        }
    }
    if removed > 0 {
        tracing::info!(
            target: "sparkles::settings::secrets",
            "removed {removed} stale temporary file(s) of an interrupted write in {}",
            dir.display()
        );
    }
}

fn all_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// `.secrets.key.PID.tmp`, the file that `generate` writes before it links the key.
fn is_key_temp(name: &str) -> bool {
    name.strip_prefix(".secrets.key.")
        .and_then(|n| n.strip_suffix(".tmp"))
        .is_some_and(all_digits)
}

/// `.NAME.PID.tmp`, the file that `write_atomic` writes before it renames it to NAME.
fn is_secret_temp(name: &str) -> bool {
    name.strip_prefix('.')
        .and_then(|n| n.strip_suffix(".tmp"))
        .and_then(|n| n.rsplit_once('.'))
        .is_some_and(|(n, pid)| all_digits(pid) && crate::models::check_secret_name(n).is_ok())
}

/// Make `dir` with mode 0700, or set that mode on it.
fn private_dir(dir: &FsPath) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir)
    }
}

/// Write `bytes` to `path` atomically: a new file in the same directory with `mode`,
/// flushed to disk, then renamed over `path`, and the directory flushed. The error of
/// the directory flush is returned. The new file is then in place, but it may not
/// survive a crash.
pub fn write_atomic(path: &FsPath, bytes: &[u8], mode: u32) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or(FsPath::new("."));
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = dir.join(format!(".{name}.{}.tmp", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(mode);
    }
    #[cfg(not(unix))]
    let _ = mode;
    let written = (|| {
        let mut f = o.open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written?;
    // The rename published the new value. Even EROFS here means the durability
    // of that publication is uncertain, so it cannot be reported as a refusal.
    sync_dir(dir).map_err(publication_error)
}

fn publication_error(error: std::io::Error) -> std::io::Error {
    std::io::Error::other(format!("file replaced but directory sync failed: {error}"))
}

/// All runtime-secret names, or an error. Opening and destructive verification must
/// never mistake an incomplete scan for an empty directory.
fn stored_names_strict(dir: &FsPath) -> anyhow::Result<BTreeSet<String>> {
    use anyhow::Context;
    #[cfg(test)]
    scan_check(ScanPoint::Directory).with_context(|| format!("reading {}", dir.display()))?;
    let rd = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // A dangling directory symlink is an error, rather than an empty store.
            return match std::fs::symlink_metadata(dir) {
                Err(m) if m.kind() == std::io::ErrorKind::NotFound => Ok(BTreeSet::new()),
                _ => Err(e).with_context(|| format!("reading {}", dir.display())),
            };
        }
        Err(e) => return Err(e).with_context(|| format!("reading {}", dir.display())),
    };
    #[cfg(test)]
    let rd = rd.enumerate().map(|(index, entry)| {
        scan_check(ScanPoint::Entry(index))?;
        entry
    });
    let mut names = BTreeSet::new();
    for entry in rd {
        let entry = entry.with_context(|| format!("reading an entry of {}", dir.display()))?;
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if crate::models::check_secret_name(&name).is_err() {
            continue;
        }
        #[cfg(test)]
        scan_check(ScanPoint::Metadata)
            .with_context(|| format!("reading metadata of {}", entry.path().display()))?;
        let md = entry
            .metadata()
            .with_context(|| format!("reading metadata of {}", entry.path().display()))?;
        anyhow::ensure!(md.is_file(), "expected a regular file for secret {name}");
        names.insert(name);
    }
    Ok(names)
}

/// The runtime values in `dir`, by name, with the time each was set. Only the names and
/// times are read, never the values.
pub fn stored(dir: &FsPath) -> BTreeMap<String, SystemTime> {
    let mut out = BTreeMap::new();
    let Ok(rd) = std::fs::read_dir(dir) else {
        return out;
    };
    for e in rd.flatten() {
        let Some(name) = e.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if crate::models::check_secret_name(&name).is_err() {
            continue;
        }
        let Ok(md) = e.metadata() else {
            continue;
        };
        if md.is_file() {
            out.insert(name, md.modified().unwrap_or(SystemTime::UNIX_EPOCH));
        }
    }
    out
}

/// All readable server secret values (model provider keys, `--model-secret` sources, and
/// runtime secrets in `<dataDir>/secrets`) for exact-value redaction before document text
/// is stored or sent to a model (C18 item 77). Values are never logged or returned.
pub fn known_values(
    st: &crate::state::AppState,
    principal: &crate::auth::Principal,
) -> Vec<String> {
    // Matching can change even a successful response's digest, length or model output.
    // Only principals with server-wide authority may observe any of those differences.
    if !principal.has(crate::auth::ServerPerm::ServerAdmin) {
        return Vec::new();
    }
    let mut seen = BTreeSet::new();
    let mut push = |raw: String| {
        let trimmed = raw.trim().to_string();
        if !trimmed.is_empty() {
            seen.insert(trimmed);
        }
    };
    if let Some(m) = st.configured_models() {
        for v in m.known_secret_values() {
            push(v);
        }
    }
    for source in st.settings.server.secret_sources().values() {
        match source {
            sparkles::vector::embed::SecretSource::Env(var) => {
                if let Ok(v) = std::env::var(var) {
                    push(v);
                }
            }
            sparkles::vector::embed::SecretSource::File(path) => {
                if let Ok(v) = std::fs::read_to_string(path) {
                    push(v);
                }
            }
        }
    }
    if let Some(dir) = st.settings.server.secrets_dir() {
        for name in stored(&dir).keys() {
            if let Ok(v) = st.settings.server.sealing.read(&dir.join(name), name) {
                push(v);
            }
        }
    }
    seen.into_iter().collect()
}

fn rfc3339(t: SystemTime) -> String {
    chrono::DateTime::<chrono::Utc>::from(t).to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

fn name_of(name: &str) -> ApiResult<()> {
    crate::models::check_secret_name(name)
        .map_err(|e| err_code(StatusCode::BAD_REQUEST, "bad-secret-name", e))
}

fn no_dir() -> crate::http::ApiError {
    err_code(
        StatusCode::CONFLICT,
        "no-data-directory",
        "this server has no data directory to keep secrets in",
    )
}

/// `GET /api/v1/server/secrets`: every secret that a source, a stored value, a provider or a
/// lock names.
async fn list(State(st): St) -> ApiResult<Json<Value>> {
    blocking(move || {
        let lock = st.settings.write_lock("", &super::MODELS);
        let _guard = lock.lock();
        let layers = &st.settings.server;
        let d = st.settings.declared();
        let declared = layers.secret_sources();
        let stored = layers.secrets_dir().map(|p| stored(&p)).unwrap_or_default();
        let mut users: BTreeMap<String, Vec<String>> = BTreeMap::new();
        if let Some(m) = st.configured_models() {
            for (provider, p) in &m.config.providers {
                for name in p.secret_names() {
                    let u = users.entry(name.to_string()).or_default();
                    if !u.contains(provider) {
                        u.push(provider.clone());
                    }
                }
            }
        }
        let channels = crate::notify::secret_users(&st);
        let names: BTreeSet<String> = declared
            .keys()
            .cloned()
            .chain(stored.keys().cloned())
            .chain(users.keys().cloned())
            .chain(channels.keys().cloned())
            .chain(d.locked_secrets().map(str::to_string))
            .collect();
        let secrets: Vec<Value> = names
            .into_iter()
            .map(|name| {
                let locked = d.secret_locked(&name);
                let set = stored.get(&name).copied();
                let source = if set.is_some() && !locked {
                    "runtime"
                } else if declared.contains_key(&name) {
                    "declared"
                } else {
                    "missing"
                };
                json!({
                    "name": name,
                    "source": source,
                    "declared": declared.contains_key(&name),
                    "locked": locked,
                    "setAt": set.map(rfc3339),
                    "overridden": set.is_some() && locked,
                    "providers": users.get(&name).cloned().unwrap_or_default(),
                    "channels": channels.get(&name).cloned().unwrap_or_default(),
                })
            })
            .collect();
        let sealing = &layers.sealing;
        let ids = sealing.ids();
        let generated = sealing.key_source() == Some("generated") && !ids.is_empty();
        Ok(Json(json!({
            "storage": sealing.storage(),
            "keySource": sealing.key_source(),
            "keyMemory": sealing.key_memory(),
            "keyExists": !ids.is_empty(),
            "keySourceType": sealing.state.mode.kind(),
            "activeKeyId": ids.first(),
            "ringKeyIds": ids,
            "staleKeyCount": layers.secrets_dir().and_then(|dir| sealing.stale_count(&dir)),
            "keyReloadRejected": sealing.rejected(),
            "recoveryKit": {
                "recommended": generated,
                "ready": !ids.is_empty() && !sealing.inventory_incomplete(),
                "command": kit_command(&st.data_dir),
                "acknowledgementFingerprint": generated.then(|| &ids[0]),
            },
            "secrets": secrets,
        })))
    })
    .await
}

async fn rotate(State(st): St, p: Option<Extension<Principal>>) -> ApiResult<Json<Value>> {
    super::http::refuse_read_only(&st)?;
    let principal = who(p);
    blocking(move || {
        let lock = st.settings.write_lock("", &super::MODELS);
        let _guard = lock.lock();
        let layers = &st.settings.server;
        let dir = layers.secrets_dir().ok_or_else(no_dir)?;
        if layers.sealing.key_memory().is_none() || layers.sealing.rejected() {
            return Err(err_code(
                StatusCode::CONFLICT,
                "secrets-key-unavailable",
                "rotation needs a valid active sealing key",
            ));
        }
        #[cfg(feature = "backup")]
        if layers.sealing.inventory_incomplete() {
            record_inventory(&st).map_err(|_| err_code(
                StatusCode::INTERNAL_SERVER_ERROR, "recovery-incomplete",
                "cannot publish recovery inventory. Repair the data directory and retry rotation",
            ))?;
        }
        let rotated = layers.sealing.rotate(&dir).map_err(|_| {
            err_code(
                StatusCode::INTERNAL_SERVER_ERROR,
                "rotation-failed",
                "cannot verify or replace secrets. Keep the full ring and retry rotation",
            )
        })?;
        tracing::info!(target: "sparkles::audit", event = "secrets_rotate", rotated, principal = principal.as_str());
        Ok(Json(json!({"rotated": rotated, "staleKeyCount": 0})))
    }).await
}

/// `PUT /api/v1/server/secrets/{name}` with `{"value": "..."}`: store a runtime value, `204`.
async fn put_secret(
    State(st): St,
    Path(name): Path<String>,
    p: Option<Extension<Principal>>,
    AdminBody(body): AdminBody,
) -> ApiResult<Response> {
    super::http::refuse_read_only(&st)?;
    name_of(&name)?;
    let value = SecretValue::from_body(&body)
        .map_err(|e| err_code(StatusCode::BAD_REQUEST, "bad-secret", e))?;
    drop(body);
    let principal = who(p);
    blocking_live(move || {
        let lock = st.settings.write_lock("", &super::MODELS);
        let _g = lock.lock();
        let d = st.settings.declared();
        if d.secret_locked(&name) {
            let field = format!("secrets.{name}");
            return Err(err_body(
                StatusCode::CONFLICT,
                json!({
                    "error": format!("the settings file locks {field}; its declared source applies"),
                    "code": "locked-by-config",
                    "scope": crate::config::Domain::Secrets,
                    "fields": [field],
                }),
            ));
        }
        let dir = st.settings.server.secrets_dir().ok_or_else(no_dir)?;
        private_dir(&dir).map_err(|e| internal(&name, e))?;
        st.settings
            .server
            .sealing
            .write(&dir, &name, value.bytes())
            .map_err(|e| internal(&name, e))?;
        drop(value);
        #[cfg(feature = "backup")]
        if st.settings.server.sealing.inventory_incomplete()
            && let Err(e) = record_inventory(&st) {
            tracing::error!("cannot update recovery inventory: {e}");
        }
        st.settings.server.secret_edited();
        if let Err(e) = super::server::apply_with(&st, &d) {
            tracing::error!(target: "sparkles::settings::secrets", "model configuration not rebuilt after storing secret {name}: {e}");
        }
        tracing::info!(
            target: "sparkles::audit",
            event = "secret_set",
            secret = name.as_str(),
            principal = principal.as_str()
        );
        Ok(StatusCode::NO_CONTENT.into_response())
    })
    .await
}

/// `DELETE /api/v1/server/secrets/{name}`: remove the runtime value, so the declared source
/// applies again, `204` whether or not there was one.
async fn delete_secret(
    State(st): St,
    Path(name): Path<String>,
    p: Option<Extension<Principal>>,
) -> ApiResult<Response> {
    super::http::refuse_read_only(&st)?;
    name_of(&name)?;
    let principal = who(p);
    blocking_live(move || {
        let lock = st.settings.write_lock("", &super::MODELS);
        let _g = lock.lock();
        let Some(dir) = st.settings.server.secrets_dir() else {
            return Ok(StatusCode::NO_CONTENT.into_response());
        };
        let removed = match std::fs::remove_file(dir.join(&name)) {
            Ok(()) => true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            Err(e) => return Err(internal(&name, e)),
        };
        if removed {
            st.settings.server.secret_edited();
            if let Err(e) = super::server::apply(&st) {
                tracing::error!(
                    target: "sparkles::settings::secrets",
                    "model configuration not rebuilt after removing secret {name}: {e}"
                );
            }
            tracing::info!(
                target: "sparkles::audit",
                event = "secret_removed",
                secret = name.as_str(),
                principal = principal.as_str()
            );
        }
        Ok(StatusCode::NO_CONTENT.into_response())
    })
    .await
}

/// A failure to write or remove a secret's file: the name and the error of the file
/// system, which never holds the value.
fn internal(name: &str, e: std::io::Error) -> crate::http::ApiError {
    if let Some(reason) = crate::config::Refusal::storage(&e) {
        return reason.into();
    }
    crate::http::err(
        StatusCode::INTERNAL_SERVER_ERROR,
        format!("cannot store secret {name}: {e}"),
    )
}

#[cfg(test)]
#[path = "secrets_tests.rs"]
mod tests;

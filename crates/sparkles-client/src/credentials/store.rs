use super::{
    Credentials, Error, Result, ServerCreds,
    native::{Native, Operation, Provider},
    private,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::File,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Storage {
    Keychain,
    File,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    provider: Storage,
    generation: uuid::Uuid,
    token_id: Option<String>,
    principal: Option<String>,
    expires: Option<String>,
}
impl Record {
    fn account(&self, base: &str) -> String {
        format!("{base}#{}", self.generation)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Index {
    version: u32,
    default_server: Option<String>,
    // A tombstone masks an old credentials.toml even after interrupted cleanup.
    servers: BTreeMap<String, Option<Record>>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    version: u32,
    // Both sides of each replacement, including any unconfirmed deletions.
    // Only the published index decides which generation must survive.
    pending: BTreeMap<String, Vec<Generation>>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Generation {
    provider: Storage,
    generation: uuid::Uuid,
}

impl From<&Record> for Generation {
    fn from(record: &Record) -> Self {
        Self {
            provider: record.provider,
            generation: record.generation,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Secrets {
    version: u32,
    tokens: BTreeMap<String, String>,
}

fn load<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    private::read(path)
        .map_err(io)?
        .map(|bytes| {
            serde_json::from_slice(&bytes)
                .map_err(|_| Error::config(format!("invalid login file {}", path.display())))
        })
        .transpose()
}
fn write(path: &Path, value: &impl Serialize) -> Result<()> {
    private::replace_login(
        path,
        &serde_json::to_vec(value).map_err(|_| Error::config("cannot encode logins"))?,
    )
    .map_err(io)
}
pub(super) fn io(e: std::io::Error) -> Error {
    Error::config(format!("private login storage: {e}"))
}

// Missing files do not require a private configuration directory for
// anonymous requests. Surface other metadata errors through private::read.
fn file_present(path: &Path) -> bool {
    !matches!(path.symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
}

struct Store<'a> {
    _lock: Option<File>,
    dir: PathBuf,
    index: Index,
    secrets: Secrets,
    journal: Journal,
    legacy: Credentials,
    provider: &'a dyn Provider,
}

impl<'a> Store<'a> {
    fn open(dir: PathBuf, edit: bool, provider: &'a dyn Provider) -> Result<Self> {
        // Ordinary anonymous requests must not create a configuration directory.
        let present = edit
            || [
                "logins.lock",
                "credentials.toml",
                "logins.json",
                "login-secrets.json",
                "login-journal.json",
            ]
            .iter()
            .any(|f| file_present(&dir.join(f)));
        let lock = if present {
            private::directory(&dir).map_err(io)?;
            let lock = private::lock(&dir.join("logins.lock")).map_err(io)?;
            private::sweep_login_temps(&dir).map_err(io)?;
            Some(lock)
        } else {
            None
        };
        let legacy = if present {
            Credentials::legacy(&dir.join("credentials.toml"))?
        } else {
            Credentials::default()
        };
        let index = if present {
            load(&dir.join("logins.json"))?
        } else {
            None
        }
        .unwrap_or_else(|| Index {
            version: 1,
            default_server: legacy.default_server.clone(),
            servers: BTreeMap::new(),
        });
        let secrets = if present {
            load(&dir.join("login-secrets.json"))?
        } else {
            None
        }
        .unwrap_or_else(|| Secrets {
            version: 1,
            tokens: BTreeMap::new(),
        });
        let journal = if present {
            load(&dir.join("login-journal.json"))?
        } else {
            None
        }
        .unwrap_or_else(|| Journal {
            version: 1,
            pending: BTreeMap::new(),
        });
        if index.version != 1 || secrets.version != 1 || journal.version != 1 {
            return Err(Error::config("unsupported login file version"));
        }
        for base in index
            .servers
            .keys()
            .chain(legacy.servers.keys())
            .chain(journal.pending.keys())
            .chain(index.default_server.iter())
        {
            if super::normalize(base, true).as_deref().ok() != Some(base) {
                return Err(Error::config("invalid saved server"));
            }
        }
        let mut store = Self {
            _lock: lock,
            dir,
            index,
            secrets,
            journal,
            legacy,
            provider,
        };
        // A locked provider must not hide a working login or block another base.
        // Failed deletions remain journalled and are retried on every open.
        for base in store.journal.pending.keys().cloned().collect::<Vec<_>>() {
            let _ = store.cleanup(&base);
        }
        Ok(store)
    }

    fn get(&self, base: &str) -> Result<Option<ServerCreds>> {
        let rec = match self.index.servers.get(base) {
            None => return Ok(self.legacy.servers.get(base).cloned()),
            Some(None) => return Ok(None),
            Some(Some(r)) => r,
        };
        let account = rec.account(base);
        let token = match rec.provider {
            Storage::Keychain => self.provider.access(&account, Operation::Get)?,
            Storage::File => self.secrets.tokens.get(&account).cloned(),
        }
        .filter(|t| !t.is_empty())
        .ok_or_else(|| Error::config("saved login is unavailable"))?;
        Ok(Some(ServerCreds {
            token,
            token_id: rec.token_id.clone(),
            principal: rec.principal.clone(),
            expires: rec.expires.clone(),
        }))
    }

    fn names(&self) -> Vec<String> {
        self.legacy
            .servers
            .keys()
            .filter(|b| !self.index.servers.contains_key(*b))
            .chain(
                self.index
                    .servers
                    .iter()
                    .filter_map(|(b, r)| r.as_ref().map(|_| b)),
            )
            .cloned()
            .collect()
    }

    fn prepare(&mut self, base: &str, new: Option<&Record>) -> Result<()> {
        let pending = self.journal.pending.entry(base.into()).or_default();
        if let Some(Some(old)) = self.index.servers.get(base) {
            let old = Generation::from(old);
            if !pending.contains(&old) {
                pending.push(old);
            }
        }
        if let Some(record) = new {
            pending.push(record.into());
        }
        self.write_journal()
    }

    fn write_journal(&self) -> Result<()> {
        write(&self.dir.join("login-journal.json"), &self.journal)
    }

    fn commit(&mut self, base: &str, record: Option<Record>) -> Result<()> {
        if record.is_none() {
            self.prepare(base, None)?;
        }
        self.index.servers.insert(base.into(), record);
        write(&self.dir.join("logins.json"), &self.index)?;
        self.cleanup(base)
    }

    fn cleanup(&mut self, base: &str) -> Result<()> {
        let published = self.index.servers.get(base);
        let current = published.and_then(Option::as_ref).map(Generation::from);
        if published.is_some() && self.legacy.servers.contains_key(base) {
            let mut legacy = self.legacy.clone();
            legacy.servers.remove(base);
            if legacy.default_server.as_deref() == Some(base) {
                legacy.default_server = None;
            }
            let data = toml::to_string(&legacy)
                .map_err(|_| Error::config("cannot encode legacy logins"))?;
            private::replace_login(&self.dir.join("credentials.toml"), data.as_bytes())
                .map_err(io)?;
            self.legacy = legacy;
        }
        let mut incomplete = Vec::new();
        for &generation in &self.journal.pending[base] {
            if Some(generation) == current {
                continue;
            }
            let account = format!("{base}#{}", generation.generation);
            match generation.provider {
                Storage::File => {
                    self.secrets.tokens.remove(&account);
                    write(&self.dir.join("login-secrets.json"), &self.secrets)?;
                }
                Storage::Keychain => {
                    // Try every entry even if an earlier one is inaccessible.
                    if !matches!(
                        self.provider.access(&account, Operation::Delete),
                        Ok(Some(_))
                    ) {
                        incomplete.push(generation);
                    }
                }
            }
        }
        if !incomplete.is_empty() {
            if incomplete != self.journal.pending[base] {
                self.journal.pending.insert(base.into(), incomplete);
                self.write_journal()?;
            }
            return Err(Error::config("keychain cleanup incomplete"));
        }
        self.journal.pending.remove(base);
        self.write_journal()
    }

    fn save(&mut self, base: &str, c: &ServerCreds, default: bool) -> Result<&'static str> {
        let echoed = [&c.principal, &c.token_id, &c.expires]
            .into_iter()
            .flatten()
            .any(|field| field.contains(&c.token));
        if c.token.is_empty() || echoed || super::normalize(base, true)? != base {
            return Err(Error::config("invalid login"));
        }
        let mut record = Record {
            provider: Storage::Keychain,
            generation: uuid::Uuid::new_v4(),
            token_id: c.token_id.clone(),
            principal: c.principal.clone(),
            expires: c.expires.clone(),
        };
        self.prepare(base, Some(&record))?;
        let account = record.account(base);
        let verified = if self
            .provider
            .access(&account, Operation::Put(&c.token))?
            .is_some()
        {
            self.provider.access(&account, Operation::Get)?
        } else {
            // None guarantees the provider was unavailable before the put.
            record.provider = Storage::File;
            let pending = self.journal.pending.get_mut(base).unwrap();
            *pending.last_mut().unwrap() = Generation::from(&record);
            self.write_journal()?;
            self.secrets.tokens.insert(account.clone(), c.token.clone());
            let path = self.dir.join("login-secrets.json");
            write(&path, &self.secrets)?;
            load::<Secrets>(&path)?
                .filter(|s| s.version == 1)
                .and_then(|mut s| s.tokens.remove(&account))
        };
        if verified.as_ref() != Some(&c.token) {
            return Err(Error::config("could not verify new login"));
        }
        if default {
            self.index.default_server = Some(base.into());
        }
        let class = if record.provider == Storage::File {
            "private plaintext file"
        } else {
            "OS keychain"
        };
        self.commit(base, Some(record))?;
        Ok(class)
    }
}

fn open(edit: bool) -> Result<Store<'static>> {
    Store::open(super::path()?.parent().unwrap().into(), edit, &Native)
}
pub(super) fn all(path: &Path) -> Result<Credentials> {
    let store = Store::open(
        path.parent()
            .ok_or_else(|| Error::config("missing credentials directory"))?
            .into(),
        false,
        &Native,
    )?;
    let mut servers = BTreeMap::new();
    for base in store.names() {
        if let Some(c) = store.get(&base)? {
            servers.insert(base, c);
        }
    }
    Ok(Credentials {
        default_server: store.index.default_server,
        servers,
    })
}
pub fn default_server() -> Result<Option<String>> {
    Ok(open(false)?.index.default_server)
}
pub fn saved(base: &str) -> Result<Option<ServerCreds>> {
    open(false)?.get(base)
}
/// Opaque identity of a saved login. Legacy entries lack a generation, so
/// keep their credential private and compare it directly until migration.
#[derive(PartialEq, Eq)]
pub struct LoginGeneration {
    generation: Option<uuid::Uuid>,
    legacy_token: Option<String>,
}

impl LoginGeneration {
    /// Check the atomically published index without prompting the keychain,
    /// opening fallback secrets or waiting for an in-progress provider write.
    pub fn is_current(&self, base: &str) -> Result<bool> {
        let legacy = super::path()?;
        let path = legacy.with_file_name("logins.json");
        if file_present(&path)
            && let Some(index) = load::<Index>(&path)?
        {
            if index.version != 1 {
                return Err(Error::config("unsupported login file version"));
            }
            if let Some(record) = index.servers.get(base) {
                return Ok(self.legacy_token.is_none()
                    && self.generation == record.as_ref().map(|r| r.generation));
            }
        }
        if self.generation.is_some() {
            return Ok(false);
        }
        if !file_present(&legacy) {
            return Ok(self.legacy_token.is_none());
        }
        let credentials = Credentials::legacy(&legacy)?;
        Ok(self.legacy_token.as_ref() == credentials.servers.get(base).map(|c| &c.token))
    }
}

/// Read a login and its publication identity in one locked snapshot.
pub fn saved_with_generation(base: &str) -> Result<(Option<ServerCreds>, LoginGeneration)> {
    let store = open(false)?;
    let generation = store
        .index
        .servers
        .get(base)
        .and_then(Option::as_ref)
        .map(|r| r.generation);
    let login = store.get(base)?;
    let legacy_token = store
        .legacy
        .servers
        .get(base)
        .filter(|_| !store.index.servers.contains_key(base))
        .map(|c| c.token.clone());
    Ok((
        login,
        LoginGeneration {
            generation,
            legacy_token,
        },
    ))
}
pub fn servers() -> Result<Vec<String>> {
    Ok(open(false)?.names())
}
pub fn save(base: &str, creds: &ServerCreds, set_default: bool) -> Result<&'static str> {
    let mut store = open(true)?;
    store.save(
        base,
        creds,
        set_default || store.index.default_server.is_none(),
    )
}
pub fn migrate(base: &str) -> Result<&'static str> {
    let mut store = open(true)?;
    let creds = store
        .get(base)?
        .ok_or_else(|| Error::config("no saved login"))?;
    store.save(base, &creds, false)
}
pub fn forget(base: &str, expected: &str) -> Result<()> {
    let mut store = open(true)?;
    if store.get(base)?.as_ref().map(|c| c.token.as_str()) != Some(expected) {
        return Err(Error::config("saved login changed during logout"));
    }
    if store.index.default_server.as_deref() == Some(base) {
        store.index.default_server = None;
    }
    store.commit(base, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    const A: &str = "https://example.org/graphs";
    const B: &str = "https://example.org/other";
    #[derive(Default)]
    struct Fake {
        mode: Cell<&'static str>,
        tokens: RefCell<BTreeMap<String, String>>,
        obstruct_index: RefCell<Option<PathBuf>>,
    }
    impl Provider for Fake {
        fn access(&self, key: &str, op: Operation<'_>) -> Result<Option<String>> {
            match self.mode.get() {
                "locked" | "denied" | "cancelled" => return Err(Error::config("access refused")),
                "unavailable" => return Ok(None),
                "cleanup" if matches!(op, Operation::Delete) => return Err(Error::config("busy")),
                "interrupt" if matches!(op, Operation::Get) => {
                    return Err(Error::config("interrupted"));
                }
                _ => (),
            }
            let mut tokens = self.tokens.borrow_mut();
            Ok(match op {
                Operation::Put(t) => {
                    tokens.insert(key.to_owned(), t.to_owned());
                    Some(String::new())
                }
                Operation::Get => {
                    if let Some(path) = self.obstruct_index.take() {
                        std::fs::create_dir(path).unwrap();
                    }
                    tokens.get(key).cloned()
                }
                Operation::Delete => {
                    tokens.remove(key);
                    Some(String::new())
                }
            })
        }
    }
    fn creds(value: &str) -> ServerCreds {
        ServerCreds {
            token: value.into(),
            ..Default::default()
        }
    }

    #[test]
    fn interrupted_plaintext_replacements_are_swept_under_the_login_lock() -> Result<()> {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("private");
        let fake = Fake::default();
        fake.mode.set("unavailable");
        let open = |edit| Store::open(dir.clone(), edit, &fake);
        // Even an interrupted first write leaves the lock file in place.
        drop(open(true)?);
        let unrelated = dir.join(".sparkles-login-not-a-temp");
        std::fs::write(&unrelated, "keep").unwrap();
        let interrupt = || {
            use std::io::Write;
            let mut tmp = private::login_temp(&dir).unwrap();
            tmp.write_all(b"unpublished-secret").unwrap();
            tmp.as_file().sync_all().unwrap();
            tmp.keep().unwrap().1
        };
        let orphan = interrupt();
        assert!(open(false)?.get(A)?.is_none());
        assert!(!orphan.exists());
        open(true)?.save(A, &creds("published-secret"), true)?;
        let orphan = interrupt();
        assert_eq!(open(false)?.get(A)?.unwrap().token, "published-secret");
        assert!(!orphan.exists());
        let orphan = interrupt();
        open(true)?.save(A, &creds("rotated-secret"), true)?;
        assert!(!orphan.exists());
        let orphan = interrupt();
        open(true)?.commit(A, None)?;
        assert!(!orphan.exists());
        assert!(open(false)?.get(A)?.is_none());
        assert_eq!(std::fs::read_to_string(&unrelated).unwrap(), "keep");
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            assert!(matches!(
                path.file_name().unwrap().to_str().unwrap(),
                "logins.lock"
                    | "logins.json"
                    | "login-journal.json"
                    | "login-secrets.json"
                    | ".sparkles-login-not-a-temp"
            ));
            assert!(!std::fs::read_to_string(path).unwrap().contains("-secret"));
        }
        Ok(())
    }

    #[test]
    fn migrate_verify_then_commit_and_mask_stale_secrets() -> Result<()> {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("private");
        let fake = Fake::default();
        private::directory(&dir).unwrap();
        let legacy = dir.join("credentials.toml");
        let bytes = format!("default_server = '{A}'\n[servers.'{A}']\ntoken='old-secret'\n");
        private::replace(&legacy, bytes.as_bytes()).unwrap();
        let open = || Store::open(dir.clone(), true, &fake);
        let mut echoed = creds("new-secret");
        echoed.principal = Some("user:new-secret".into());
        assert!(open()?.save(A, &echoed, true).is_err());
        assert!(fake.tokens.borrow().is_empty());
        for mode in ["locked", "denied", "cancelled", "interrupt"] {
            fake.mode.set(mode);
            assert!(open()?.save(A, &creds("replacement"), false).is_err());
            fake.mode.set("");
            assert_eq!(open()?.get(A)?.unwrap().token, "old-secret");
            assert!(fake.tokens.borrow().is_empty());
            assert!(open()?.journal.pending.is_empty());
            assert!(!dir.join("login-secrets.json").exists());
        }
        // Refuse publication *after* the new keychain entry was verified.
        let index = dir.join("logins.json");
        fake.obstruct_index.replace(Some(index.clone()));
        assert!(open()?.save(A, &creds("unpublished"), false).is_err());
        assert_eq!(fake.tokens.borrow().len(), 1);
        std::fs::remove_dir(index).unwrap();
        assert_eq!(open()?.get(A)?.unwrap().token, "old-secret");
        assert!(fake.tokens.borrow().is_empty());
        fake.mode.set("unavailable");
        open()?.save(A, &creds("fallback-secret"), false)?;
        open()?.save(B, &creds("second-secret"), false)?;
        assert!(
            !std::fs::read_to_string(&legacy)
                .unwrap()
                .contains("old-secret")
        );
        fake.mode.set("");
        open()?.save(A, &creds("keychain-secret"), false)?;
        let account = |store: &Store<'_>, base: &str| {
            store.index.servers[base].as_ref().unwrap().account(base)
        };
        let first = account(&open()?, A);
        let fallback = account(&open()?, B);
        assert_eq!(
            open()?.secrets.tokens,
            BTreeMap::from([(fallback.clone(), "second-secret".into())])
        );
        assert_eq!(
            *fake.tokens.borrow(),
            BTreeMap::from([(first.clone(), "keychain-secret".into())])
        );
        assert!(
            !std::fs::read_to_string(dir.join("login-secrets.json"))
                .unwrap()
                .contains("fallback-secret")
        );
        assert!(
            !std::fs::read_to_string(dir.join("logins.json"))
                .unwrap()
                .contains("secret")
        );
        private::replace(&legacy, bytes.as_bytes()).unwrap();
        fake.mode.set("unavailable");
        assert!(open()?.get(A).is_err());
        assert_eq!(open()?.get(B)?.unwrap().token, "second-secret");
        fake.mode.set("");
        assert_eq!(open()?.get(A)?.unwrap().token, "keychain-secret");
        assert!(!format!("{:?}", open()?.get(A)?).contains("secret"));
        fake.mode.set("cleanup");
        assert!(open()?.save(A, &creds("rotated"), false).is_err());
        let second = account(&open()?, A);
        assert_eq!(
            *fake.tokens.borrow(),
            BTreeMap::from([
                (first.clone(), "keychain-secret".into()),
                (second.clone(), "rotated".into())
            ])
        );
        assert_eq!(open()?.get(A)?.unwrap().token, "rotated");
        fake.mode.set("");
        assert!(open()?.journal.pending.is_empty());
        assert_eq!(
            *fake.tokens.borrow(),
            BTreeMap::from([(second.clone(), "rotated".into())])
        );
        // A failed verification against an existing published generation
        // must preserve only that generation, even across a locked reopen.
        fake.mode.set("interrupt");
        assert!(open()?.save(A, &creds("interrupted"), false).is_err());
        fake.mode.set("cleanup");
        let pending = open()?;
        assert_eq!(pending.get(A)?.unwrap().token, "rotated");
        let orphan = format!("{A}#{}", pending.journal.pending[A][0].generation);
        assert_eq!(
            *fake.tokens.borrow(),
            BTreeMap::from([
                (second.clone(), "rotated".into()),
                (orphan.clone(), "interrupted".into())
            ])
        );
        drop(pending);
        // Simulate a crash between deletion and journal retirement.
        fake.tokens.borrow_mut().remove(&orphan);
        fake.mode.set("");
        assert!(open()?.journal.pending.is_empty());
        assert_eq!(
            *fake.tokens.borrow(),
            BTreeMap::from([(second, "rotated".into())])
        );
        fake.mode.set("cleanup");
        assert!(open()?.commit(A, None).is_err());
        assert!(open()?.get(A)?.is_none());
        fake.mode.set("");
        assert!(open()?.journal.pending.is_empty());
        assert!(fake.tokens.borrow().is_empty());
        assert_eq!(
            open()?.secrets.tokens,
            BTreeMap::from([(fallback, "second-secret".into())])
        );
        open()?.commit(B, None)?;
        assert!(open()?.secrets.tokens.is_empty());
        private::replace(&legacy, bytes.as_bytes()).unwrap();
        assert!(open()?.get(A)?.is_none());
        assert!(open()?.names().is_empty());
        Ok(())
    }

    #[test]
    fn refuse_future_versions_before_writes_and_redact_errors() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("private");
        let fake = Fake::default();
        private::directory(&dir).unwrap();
        for file in [
            "logins.json",
            "login-secrets.json",
            "credentials.toml",
            "login-journal.json",
        ] {
            let path = dir.join(file);
            for bytes in [
                r#"{"version":2,"servers":{}}"#,
                r#"{"version":2,"tokens":{}}"#,
                r#"{"version":2,"pending":{}}"#,
                "invalid-secret",
            ] {
                private::replace(&path, bytes.as_bytes()).unwrap();
                let error = Store::open(dir.clone(), true, &fake).err().unwrap();
                assert!(!format!("{error:?}").contains("invalid-secret"));
                assert_eq!(std::fs::read_to_string(&path).unwrap(), bytes);
            }
            std::fs::remove_file(path).unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn refuse_public_files_directories_and_links() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("private");
        private::directory(&dir).unwrap();
        let file = dir.join("credentials.toml");
        private::replace(&file, b"").unwrap();
        let mode =
            |p: &Path, m| std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
        mode(&file, 0o644);
        assert!(Credentials::load_from(&file).is_err());
        mode(&file, 0o600);
        mode(&dir, 0o755);
        assert!(Credentials::load_from(&file).is_err());
        mode(&dir, 0o700);
        std::fs::hard_link(&file, dir.join("alias")).unwrap();
        assert!(Credentials::load_from(&file).is_err());
        std::fs::remove_file(&file).unwrap();
        symlink(dir.join("alias"), &file).unwrap();
        assert!(Credentials::load_from(&file).is_err());
    }

    #[cfg(feature = "native-credentials")]
    #[test]
    #[ignore = "requires an isolated OS account with an unlocked keychain or session Secret Service"]
    fn isolated_native_account() -> Result<()> {
        let key = format!("https://example.invalid/{}", uuid::Uuid::new_v4());
        assert!(
            Native
                .access(&key, Operation::Put("example-secret"))?
                .is_some()
        );
        let value = Native.access(&key, Operation::Get);
        Native.access(&key, Operation::Delete)?;
        assert_eq!(value?.as_deref(), Some("example-secret"));
        assert!(Native.access(&key, Operation::Get).is_err());
        assert!(Native.access(&key, Operation::Delete)?.is_some());
        Ok(())
    }
}

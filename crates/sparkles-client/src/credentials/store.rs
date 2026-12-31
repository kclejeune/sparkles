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
    private::replace(
        path,
        &serde_json::to_vec(value).map_err(|_| Error::config("cannot encode logins"))?,
    )
    .map_err(io)
}
pub(super) fn io(e: std::io::Error) -> Error {
    Error::config(format!("private login storage: {e}"))
}

struct Store<'a> {
    _lock: Option<File>,
    dir: PathBuf,
    index: Index,
    secrets: Secrets,
    legacy: Credentials,
    provider: &'a dyn Provider,
}

impl<'a> Store<'a> {
    fn open(dir: PathBuf, edit: bool, provider: &'a dyn Provider) -> Result<Self> {
        // Ordinary anonymous requests must not create a configuration directory.
        let present = edit
            || ["credentials.toml", "logins.json", "login-secrets.json"]
                .iter()
                .any(|f| match dir.join(f).symlink_metadata() {
                    Ok(_) => true,
                    Err(e) => e.kind() != std::io::ErrorKind::NotFound,
                });
        let lock = if present {
            private::directory(&dir).map_err(io)?;
            Some(private::lock(&dir.join("logins.lock")).map_err(io)?)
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
        if index.version != 1 || secrets.version != 1 {
            return Err(Error::config("unsupported login file version"));
        }
        for base in index
            .servers
            .keys()
            .chain(legacy.servers.keys())
            .chain(index.default_server.iter())
        {
            if super::normalize(base, true).as_deref().ok() != Some(base) {
                return Err(Error::config("invalid saved server"));
            }
        }
        Ok(Self {
            _lock: lock,
            dir,
            index,
            secrets,
            legacy,
            provider,
        })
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

    fn commit(&mut self, base: &str, record: Option<Record>) -> Result<()> {
        let old = self.index.servers.insert(base.into(), record).flatten();
        write(&self.dir.join("logins.json"), &self.index)?;
        // Only after the authoritative index is durable may the prior secret go.
        if self.legacy.servers.remove(base).is_some() {
            if self.legacy.default_server.as_deref() == Some(base) {
                self.legacy.default_server = None;
            }
            let data = toml::to_string(&self.legacy)
                .map_err(|_| Error::config("cannot encode legacy logins"))?;
            private::replace(&self.dir.join("credentials.toml"), data.as_bytes()).map_err(io)?;
        }
        if let Some(old) = old {
            let account = old.account(base);
            match old.provider {
                Storage::File => {
                    self.secrets.tokens.remove(&account);
                    write(&self.dir.join("login-secrets.json"), &self.secrets)?;
                }
                Storage::Keychain => {
                    self.provider
                        .access(&account, Operation::Delete)?
                        .ok_or_else(|| Error::config("keychain cleanup incomplete"))?;
                }
            }
        }
        Ok(())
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
        let account = record.account(base);
        let verified = if self
            .provider
            .access(&account, Operation::Put(&c.token))?
            .is_some()
        {
            self.provider.access(&account, Operation::Get)?
        } else {
            record.provider = Storage::File;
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
    }
    impl Provider for Fake {
        fn access(&self, key: &str, op: Operation<'_>) -> Result<Option<String>> {
            match self.mode.get() {
                "locked" | "denied" | "cancelled" => return Err(Error::config("access refused")),
                "unavailable" => return Ok(None),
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
                Operation::Get => tokens.get(key).cloned(),
                Operation::Delete => tokens.remove(key),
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
            assert_eq!(open()?.get(A)?.unwrap().token, "old-secret");
            assert!(!dir.join("login-secrets.json").exists());
        }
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
        open()?.commit(A, None)?;
        private::replace(&legacy, bytes.as_bytes()).unwrap();
        assert!(open()?.get(A)?.is_none());
        assert_eq!(open()?.names(), [B]);
        Ok(())
    }

    #[test]
    fn refuse_future_versions_before_writes_and_redact_errors() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("private");
        let fake = Fake::default();
        private::directory(&dir).unwrap();
        for file in ["logins.json", "login-secrets.json", "credentials.toml"] {
            let path = dir.join(file);
            for bytes in [
                r#"{"version":2,"servers":{}}"#,
                r#"{"version":2,"tokens":{}}"#,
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
    #[ignore = "run with an isolated native keychain"]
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
        Ok(())
    }
}

use super::{DesktopSession, SessionOverlay, channel, identity};
use crate::config::{instances::valid_name, layout::Layout};
use anyhow::{Context, Result, ensure};
use axum::Router;
use serde::{Deserialize, Serialize};
use sparkles_client::credentials::private;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

pub(super) fn now() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}

fn valid_key(key: &str) -> bool {
    key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit())
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Owner {
    version: u32,
    pid: u32,
    started: String,
    pub(super) ipc: u16,
    pub(super) session: DesktopSession,
    pub(super) desktop: Option<(String, Layout)>,
}

// An inspection error is indeterminate. It denies admission, but is never
// evidence that a generation can be removed or overwritten.
#[derive(PartialEq, Eq)]
enum Liveness {
    Verified,
    ConfirmedStale,
}

impl Owner {
    fn path(key: &str) -> Result<PathBuf> {
        ensure!(valid_key(key), "invalid local channel");
        Ok(identity::directory()?.join(format!("{key}.json")))
    }

    fn read(key: &str) -> Result<Self> {
        let data = private::read(&Self::path(key)?)?.context("local owner unavailable")?;
        let record: Self = serde_json::from_slice(&data).context("invalid local owner")?;
        ensure!(
            record.version == 1 && record.session.channel == key,
            "invalid local owner record"
        );
        Ok(record)
    }

    fn live(&self) -> Result<Liveness> {
        let generation = self.session.generation.parse::<Uuid>()?;
        // Check the lease first. A crashed process releases it even when
        // the OS can no longer return a creation time for its PID.
        if now()? >= self.session.expires_at
            || !private::is_locked(&identity::directory()?.join(generation.to_string()))?
            || identity::start(self.pid)? != self.started
        {
            return Ok(Liveness::ConfirmedStale);
        }
        Ok(Liveness::Verified)
    }

    pub(super) fn verify(&self, path: &Path) -> Result<()> {
        ensure!(
            self.live()? == Liveness::Verified && identity::key(path)? == self.session.channel,
            "local owner expired or changed"
        );
        identity::verify(
            path,
            self.pid,
            &self.started,
            &self.session.origin,
            self.ipc,
        )
    }
}

// Run under publish.lock after the new record is durable. A crash can
// strand either an unpublished lease or a retired one. An unlocked lease
// still referenced by any record is evidence for that catalog's next
// publisher. Leave all leases alone if the references cannot be read.
fn reap_orphan_leases(dir: &Path) -> Result<()> {
    let mut referenced = std::collections::HashSet::new();
    let mut leases = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if let Some(key) = name.strip_suffix(".json").filter(|key| valid_key(key)) {
            referenced.insert(Owner::read(key)?.session.generation.parse::<Uuid>()?);
        } else if let Ok(id) = name.parse::<Uuid>()
            && id.to_string() == name
        {
            leases.push(id);
        }
    }
    for id in leases {
        if !referenced.contains(&id) {
            let path = dir.join(id.to_string());
            if fs::symlink_metadata(&path).is_ok_and(|m| m.is_file() && m.len() == 0)
                && private::is_locked(&path).is_ok_and(|busy| !busy)
            {
                let _ = fs::remove_file(path);
            }
        }
    }
    Ok(())
}

fn status(layout: Layout, name: &str, entry: &DesktopSession) -> Result<Liveness> {
    if now()? >= entry.expires_at {
        return Ok(Liveness::ConfirmedStale);
    }
    let owner = Owner::read(&entry.channel)?;
    if owner.session.generation != entry.generation {
        // A malformed or unreadable replacement is not evidence of a
        // successful handover.
        owner.live()?;
        return Ok(Liveness::ConfirmedStale);
    }
    ensure!(
        owner.session == *entry && owner.desktop.as_ref() == Some(&(name.to_owned(), layout)),
        "Desktop session changed"
    );
    owner.live()
}

fn overlay<T>(
    layout: Layout,
    edit: impl FnOnce(&mut std::collections::BTreeMap<String, DesktopSession>) -> Result<T>,
) -> Result<T> {
    edit_overlay(&layout.config()?, layout, None, edit)
}

fn edit_overlay<T>(
    dir: &Path,
    layout: Layout,
    requested: Option<&str>,
    edit: impl FnOnce(&mut std::collections::BTreeMap<String, DesktopSession>) -> Result<T>,
) -> Result<T> {
    private::directory(dir)?;
    let _guard = private::lock(&dir.join("desktop-session.lock"))?;
    let file = dir.join("desktop-session.json");
    let mut doc: SessionOverlay = match private::read(&file)? {
        None => SessionOverlay {
            version: 1,
            sessions: Default::default(),
        },
        Some(data) => {
            let value = crate::config::parse(&file, std::str::from_utf8(&data)?)?;
            serde_json::from_value(value).context("invalid Desktop session overlay")?
        }
    };
    ensure!(doc.version == 1, "unsupported Desktop session version");
    for (name, entry) in &doc.sessions {
        ensure!(
            (name == "desktop" || valid_name(name))
                && valid_key(&entry.channel)
                && entry.generation.parse::<Uuid>().is_ok()
                && entry.origin.starts_with("http://127.0.0.1:"),
            "invalid Desktop session"
        );
        identity::address(&entry.origin)?;
    }
    let before = doc.sessions.clone();
    let mut inspection = Ok(());
    doc.sessions
        .retain(|name, entry| match status(layout, name, entry) {
            Ok(Liveness::Verified) => true,
            Ok(Liveness::ConfirmedStale) => false,
            Err(error) => {
                if requested == Some(name.as_str()) {
                    inspection = Err(error);
                }
                true
            }
        });
    let result = inspection.and_then(|()| edit(&mut doc.sessions));
    if before != doc.sessions {
        private::replace(&file, &serde_json::to_vec_pretty(&doc)?)?;
    }
    result
}

/// The owner retains its catalog lease until after this guard is dropped.
/// Abort admission before removing discovery metadata, even on an I/O error.
pub struct Advertisement {
    registration: Arc<Registration>,
    task: tokio::task::JoinHandle<()>,
}

struct Registration {
    owner: Owner,
    active: Arc<AtomicBool>,
    lease: Mutex<Option<fs::File>>,
    lease_path: PathBuf,
}

impl Advertisement {
    pub fn serve(path: &Path, origin: String) -> Result<Self> {
        Self::publish(path, Some(origin), None, None, u64::MAX)
    }

    pub fn desktop(path: &Path, name: &str, layout: Layout, backend: Router) -> Result<Self> {
        Self::desktop_for(path, name, layout, backend, Duration::from_secs(86400))
    }

    /// Shorter consent windows use the same deadline and cleanup path.
    pub fn desktop_for(
        path: &Path,
        name: &str,
        layout: Layout,
        backend: Router,
        lifetime: Duration,
    ) -> Result<Self> {
        ensure!(
            name == "desktop" || valid_name(name),
            "invalid workspace name"
        );
        Self::publish(
            path,
            None,
            Some((name.to_owned(), layout)),
            Some(backend),
            now()? + lifetime.as_secs().min(86400),
        )
    }

    pub fn expired(&self) -> bool {
        !self.registration.active.load(Ordering::Acquire)
            || now().is_ok_and(|t| t >= self.registration.owner.session.expires_at)
    }

    fn publish(
        path: &Path,
        origin: Option<String>,
        desktop: Option<(String, Layout)>,
        backend: Option<Router>,
        expires_at: u64,
    ) -> Result<Self> {
        let path = path.canonicalize()?;
        let key = identity::key(&path)?;
        let file = Owner::path(&key)?;
        let pid = std::process::id();
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0))?;
        listener.set_nonblocking(true)?;
        let ipc = listener.local_addr()?.port();
        let listener = tokio::net::TcpListener::from_std(listener)?;
        let generation = Uuid::new_v4().to_string();
        let owner = Owner {
            version: 1,
            pid,
            started: identity::start(pid)?,
            ipc,
            desktop,
            session: DesktopSession {
                origin: origin.unwrap_or_else(|| format!("http://127.0.0.1:{ipc}")),
                generation: generation.clone(),
                channel: key.clone(),
                expires_at,
            },
        };
        let dir = identity::directory()?;
        // Declare the guard outside the lock scope so a failed publish
        // releases publish.lock before Registration::drop takes it again.
        let guard;
        {
            let _lock = private::lock(&dir.join("publish.lock"))?;
            let lease_path = dir.join(generation);
            let lease = private::lock(&lease_path)?;
            guard = Arc::new(Registration {
                owner,
                active: Arc::new(AtomicBool::new(true)),
                lease: Mutex::new(Some(lease)),
                lease_path,
            });
            guard.owner.verify(&path)?;
            if private::read(&file)?.is_some() {
                let previous = Owner::read(&key)?;
                // Older publishers unlinked the lease first. Only a verified
                // catalog holder may repair that specific missing-file state.
                // Other inspection failures remain indeterminate.
                let old = previous.session.generation.parse::<Uuid>()?;
                let missing = fs::symlink_metadata(dir.join(old.to_string()))
                    .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
                ensure!(
                    missing || previous.live()? == Liveness::ConfirmedStale,
                    "catalog is already advertised"
                );
            }
            private::replace(&file, &serde_json::to_vec(&guard.owner)?)?;
            if let Err(error) = reap_orphan_leases(&dir) {
                tracing::warn!("Could not clean up local owner leases: {error}");
            }
        }
        if let Some((name, layout)) = &guard.owner.desktop {
            overlay(*layout, |sessions| {
                ensure!(!sessions.contains_key(name), "Desktop name already shared");
                sessions.insert(name.clone(), guard.owner.session.clone());
                Ok(())
            })?;
        }
        let registration = guard.clone();
        let task = tokio::spawn(async move {
            // Dropping listen drops its JoinSet, including connections blocked
            // on socket writes. Do that before any blocking metadata cleanup.
            tokio::select! {
                biased;
                _ = expiration(expires_at) => (),
                _ = channel::listen(listener, guard.owner.clone(), path, backend, guard.active.clone()) => (),
            }
            guard.active.store(false, Ordering::Release);
            let _ = tokio::task::spawn_blocking(move || guard.revoke()).await;
        });
        Ok(Self { registration, task })
    }
}

// Bound the lifetime by both elapsed and wall time. Recheck wall time on
// resume from suspend, when the monotonic clock may not have advanced.
async fn expiration(expires_at: u64) {
    if expires_at == u64::MAX {
        return std::future::pending().await;
    }
    let end = UNIX_EPOCH + Duration::from_secs(expires_at);
    let deadline =
        tokio::time::Instant::now() + end.duration_since(SystemTime::now()).unwrap_or_default();
    while let Ok(remaining) = end.duration_since(SystemTime::now()) {
        if tokio::time::Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep_until(
            deadline.min(tokio::time::Instant::now() + remaining.min(Duration::from_secs(1))),
        )
        .await;
    }
}

impl Registration {
    fn remove(&self) -> Result<()> {
        let key = &self.owner.session.channel;
        let _lock = private::lock(&identity::directory()?.join("publish.lock"))?;
        if Owner::read(key).is_ok_and(|o| o == self.owner) {
            fs::remove_file(Owner::path(key)?)?;
        }
        if let Some((name, layout)) = &self.owner.desktop {
            overlay(*layout, |sessions| {
                if sessions.get(name) == Some(&self.owner.session) {
                    sessions.remove(name);
                }
                Ok(())
            })?;
        }
        Ok(())
    }

    fn revoke(&self) {
        if self.lease.lock().unwrap().take().is_none() {
            return;
        }
        if let Err(e) = self.remove() {
            tracing::warn!("Could not clean up local owner metadata: {e}");
        } else {
            let _ = fs::remove_file(&self.lease_path);
        }
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        // Also unwind partially published metadata on a failed overlay edit.
        self.revoke();
    }
}

impl Drop for Advertisement {
    fn drop(&mut self) {
        self.registration.active.store(false, Ordering::Release);
        self.task.abort();
        self.registration.revoke();
    }
}

pub enum Running {
    Server(String),
    Desktop(DesktopOwner),
}

/// Retain the verified generation across a native confirmation dialog and
/// capability renewals. Never resolve a replacement by workspace name.
#[derive(Clone)]
pub struct DesktopOwner {
    owner: Owner,
    path: PathBuf,
}

impl DesktopOwner {
    pub fn target(&self) -> String {
        format!("@desktop/{}", self.owner.desktop.as_ref().unwrap().0)
    }

    pub fn connect(&self) -> Result<Connection> {
        let (name, layout) = self
            .owner
            .desktop
            .as_ref()
            .context("not a Desktop session")?;
        self.owner.verify(&self.path)?;
        ensure!(
            self.owner == Owner::read(&self.owner.session.channel)?
                && self.owner.session == lookup(*layout, name)?,
            "Desktop session changed"
        );
        Connection::issue(self.owner.clone())
    }
}

/// Discovery is only a hint after a real lock refusal. Never try to take the
/// writer lock, connect to a candidate HTTP port or open a second catalog.
pub fn discover(error: &anyhow::Error) -> Option<Running> {
    let sparkles::Error::Locked { path, pid } = error.downcast_ref::<sparkles::Error>()? else {
        return None;
    };
    let owner = Owner::read(&identity::key(path).ok()?).ok()?;
    if pid.is_some_and(|value| value != owner.pid) {
        return None;
    }
    owner.verify(path).ok()?;
    let hint = match &owner.desktop {
        Some((name, layout)) => {
            let entry = lookup(*layout, name).ok()?;
            if entry != owner.session {
                return None;
            }
            Running::Desktop(DesktopOwner {
                owner: owner.clone(),
                path: path.clone(),
            })
        }
        None => Running::Server(owner.session.origin.clone()),
    };
    channel::exchange(&owner, channel::PROBE).ok()?;
    Some(hint)
}

fn lookup(layout: Layout, name: &str) -> Result<DesktopSession> {
    ensure!(
        layout.config()?.join("desktop-session.json").try_exists()?,
        "Desktop sharing is off or expired"
    );
    edit_overlay(&layout.config()?, layout, Some(name), |sessions| {
        sessions
            .get(name)
            .cloned()
            .context("Desktop sharing is off or expired")
    })
}

/// Carry only the verified generation and identity through argument parsing.
/// A replaced session must require a fresh selection, even at the same origin.
pub fn select(layout: Layout, name: &str, path: &Path) -> Result<String> {
    let entry = lookup(layout, name)?;
    let owner = Owner::read(&entry.channel)?;
    ensure!(
        owner.session == entry && owner.desktop.as_ref() == Some(&(name.to_owned(), layout)),
        "Desktop session changed"
    );
    owner.verify(path)?;
    Ok(format!(
        "@desktop/{name}/{}/{}",
        entry.channel, entry.generation
    ))
}

pub struct Connection {
    pub base: String,
    pub token: String,
    pub(super) owner: Owner,
}

impl Connection {
    pub fn open(selection: &str) -> Result<Self> {
        let mut parts = selection.split('/');
        let (Some("@desktop"), Some(name), Some(key), Some(generation), None) = (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
        ) else {
            anyhow::bail!("invalid Desktop selection")
        };
        let owner = Owner::read(key)?;
        let (expected, layout) = owner.desktop.as_ref().context("not a Desktop session")?;
        ensure!(
            expected == name
                && owner.session.generation == generation
                && owner.session == lookup(*layout, name)?,
            "Desktop session changed"
        );
        Self::issue(owner)
    }

    fn issue(owner: Owner) -> Result<Self> {
        let token =
            channel::exchange(&owner, channel::ISSUE).context("Desktop capability refused")?;
        Ok(Self {
            base: owner.session.origin.clone(),
            token,
            owner,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn overlay_is_closed_and_separate_from_static_roots() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dir = root.path().join("config");
        private::directory(&dir)?;
        let file = dir.join("desktop-session.json");
        let read = || edit_overlay(&dir, Layout::Native, None, |_| Ok(()));
        for input in [
            r#"{"version":2,"sessions":{}}"#,
            r#"{"version":1,"sessions":{},"include":[]}"#,
            r#"{"version":1,"sessions":{},"instances":{}}"#,
            r#"{"version":1,"sessions":{},"sessions":{}}"#,
            r#"{"version":1,"sessions":{"desktop":{"origin":"http://example.org","token":"secret"}}}"#,
        ] {
            private::replace(&file, input.as_bytes())?;
            assert!(read().is_err());
            assert_eq!(fs::read_to_string(&file)?, input);
        }
        let valid = br#"{"version":1,"sessions":{}}"#;
        private::replace(&file, valid)?;
        read()?;
        assert!(crate::config::Documents::read(std::slice::from_ref(&file)).is_err());
        let config = dir.join("sparkles.json");
        fs::write(
            &config,
            r#"{"version":1,"include":["desktop-session.json"]}"#,
        )?;
        assert!(crate::config::Documents::read(&[config]).is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::{PermissionsExt, symlink};
            fs::set_permissions(&file, fs::Permissions::from_mode(0o644))?;
            assert!(read().is_err());
            fs::remove_file(&file)?;
            symlink(root.path(), &file)?;
            assert!(read().is_err());
        }
        Ok(())
    }

    #[test]
    fn invalid_or_expired_discovery_metadata_cannot_redirect() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dir = root.path().join("config");
        private::directory(&dir)?;
        let file = dir.join("desktop-session.json");
        let mut entry = json!({"generation":Uuid::new_v4(),"expiresAt":1,"channel":"b".repeat(64)});
        for origin in [
            "https://example.org",
            "http://localhost:123",
            "http://127.0.0.1:80/path",
            "http://127.0.0.1:0",
            "http://127.0.0.1:123",
        ] {
            entry["origin"] = json!(origin);
            private::replace(
                &file,
                &serde_json::to_vec(&json!({"version":1,"sessions":{"desk":entry}}))?,
            )?;
            let result = edit_overlay(&dir, Layout::Native, None, |sessions| {
                Ok(sessions.is_empty())
            });
            if origin == "http://127.0.0.1:123" {
                assert!(result?);
                assert_eq!(
                    serde_json::from_slice::<serde_json::Value>(&fs::read(&file)?)?["sessions"],
                    json!({})
                );
            } else {
                assert!(result.is_err())
            }
        }
        Ok(())
    }

    #[test]
    fn reused_port_never_receives_a_bearer() -> Result<()> {
        use std::io::{Read, Write};
        let original = std::net::TcpListener::bind("127.0.0.1:0")?;
        let addr = original.local_addr()?;
        let base = format!("http://{addr}");
        let pid = std::process::id();
        let connection = Connection {
            owner: Owner {
                version: 1,
                pid,
                started: identity::start(pid)?,
                ipc: addr.port(),
                session: DesktopSession {
                    origin: base.clone(),
                    generation: Uuid::new_v4().to_string(),
                    channel: "c".repeat(64),
                    expires_at: now()? + 60,
                },
                desktop: Some(("desk".into(), Layout::Native)),
            },
            base,
            token: "capability-sentinel".into(),
        };
        let client = connection.blocking()?;
        drop(original);
        let trap = std::net::TcpListener::bind(addr)?;
        trap.set_nonblocking(true)?;
        let request = std::thread::spawn(move || {
            client
                .post(format!("{}/api/v1/datasets/main/sparql", connection.base))
                .bearer_auth(connection.token)
                .send()
        });
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let mut stream = runtime.block_on(async {
            let listener = tokio::net::TcpListener::from_std(trap)?;
            let (stream, _) =
                tokio::time::timeout(std::time::Duration::from_secs(10), listener.accept())
                    .await??;
            stream.into_std().map_err(anyhow::Error::from)
        })?;
        stream.set_nonblocking(false)?;
        stream.set_read_timeout(Some(std::time::Duration::from_secs(10)))?;
        let mut id = [0; 16];
        stream.read_exact(&mut id)?;
        stream.write_all(&[0; 32])?;
        let mut rest = Vec::new();
        stream.read_to_end(&mut rest)?;
        assert!(rest.is_empty());
        assert!(request.join().unwrap().is_err());
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn interrupted_server_replacement_recovers_and_reaps_orphans() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let _catalog = sparkles::catalog::lock_data_dir(dir.path())?;
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let rt = tokio::runtime::Runtime::new()?;
        let _entered = rt.enter();
        let publish =
            || Advertisement::serve(dir.path(), format!("http://{}", listener.local_addr()?));
        let first = publish()?;
        let old = first.registration.owner.clone();
        let lease = first.registration.lease_path.clone();
        let record = Owner::path(&old.session.channel)?;
        drop(first);

        // An older publisher could die after unlinking the lease but before
        // replacing the non-expiring record.
        private::replace(&record, &serde_json::to_vec(&old)?)?;
        assert!(!lease.exists());
        let second = publish()?;
        assert!(publish().is_err(), "replaced a live server");
        let next = second.registration.owner.clone();
        let next_lease = second.registration.lease_path.clone();
        drop(second);

        // Simulate a crash just after the rename. Both leases are unlocked,
        // but the new record still needs its lease for stale detection.
        {
            let _lock = private::lock(&identity::directory()?.join("publish.lock"))?;
            drop(private::lock(&lease)?);
            drop(private::lock(&next_lease)?);
            private::replace(&record, &serde_json::to_vec(&next)?)?;
        }
        let other = tempfile::tempdir()?;
        let _other_catalog = sparkles::catalog::lock_data_dir(other.path())?;
        let live =
            Advertisement::serve(other.path(), format!("http://{}", listener.local_addr()?))?;
        assert!(!lease.exists());
        assert!(next_lease.exists());
        let current = publish()?;
        assert!(!next_lease.exists());
        live.registration.owner.verify(other.path())?;
        let busy = sparkles::catalog::lock_data_dir(dir.path()).err().unwrap();
        assert!(matches!(discover(&busy.into()), Some(Running::Server(_))));
        drop(current);
        assert!(!record.exists());
        drop(publish()?);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn pid_reuse_and_forged_catalog_are_refused() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let lock = sparkles::catalog::lock_data_dir(dir.path())?;
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let rt = tokio::runtime::Runtime::new()?;
        let _entered = rt.enter();
        let advert =
            Advertisement::serve(dir.path(), format!("http://{}", listener.local_addr()?))?;
        let busy = sparkles::catalog::lock_data_dir(dir.path()).err().unwrap();
        assert!(matches!(discover(&busy.into()), Some(Running::Server(_))));
        let mut reused = advert.registration.owner.clone();
        reused.started.push('0');
        assert!(reused.verify(dir.path()).is_err());
        let forged = tempfile::tempdir()?;
        fs::copy(
            dir.path().join("catalog.lock"),
            forged.path().join("catalog.lock"),
        )?;
        assert!(advert.registration.owner.verify(forged.path()).is_err());
        drop(listener);
        assert!(advert.registration.owner.verify(dir.path()).is_err());
        drop(advert);
        drop(lock);
        Ok(())
    }
}

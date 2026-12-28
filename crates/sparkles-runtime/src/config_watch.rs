//! `serve --watch-config`: reload the configuration files when they change. It is on by
//! default on Unix whenever `serve` is given a file that a SIGHUP reads again.
//!
//! Kubernetes updates a mounted ConfigMap or Secret by writing a new directory of files
//! and swapping the `..data` symlink to it, and it sends the process no signal. Editors
//! and configuration management tools also replace files by renaming. The watcher
//! therefore polls: every [`INTERVAL`] it reads each watched file through its path,
//! following symlinks, and hashes the contents. Comparing contents rather than
//! modification times catches a symlink swap and ignores a touch that changes nothing.
//!
//! A change is acted on once the files have stayed the same for one more poll and at
//! least [`SETTLE`], so that several files written one after another, or a file written
//! in pieces, give one reload. The managed server submits the same coalesced reload
//! as SIGHUP and keeps the previous generation if a policy fails validation.
//! Invalid contents are handled once. Only transient conflicts retry unchanged.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// How often the watched files are read.
pub const INTERVAL: Duration = Duration::from_secs(2);

/// How long the files must stay unchanged after a change before the reload runs.
pub const SETTLE: Duration = Duration::from_secs(1);

/// The timing of a watcher; [`Timing::default`] is what `serve` uses.
#[derive(Clone, Copy, Debug)]
pub struct Timing {
    pub interval: Duration,
    pub settle: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Timing {
            interval: INTERVAL,
            settle: SETTLE,
        }
    }
}

/// A running watcher; it stops when dropped.
pub struct Watcher {
    handle: Option<std::thread::JoinHandle<()>>,
    stop: Arc<AtomicBool>,
    observer: Arc<ReloadObserver>,
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.handle.take() {
            handle.thread().unpark();
            if handle.thread().id() != std::thread::current().id() {
                let _ = handle.join();
            }
        }
    }
}

impl Watcher {
    pub fn observer(&self) -> Arc<ReloadObserver> {
        self.observer.clone()
    }

    /// Keep the watcher running for the life of the process.
    pub fn detach(self) {
        std::mem::forget(self);
    }
}

/// The contents of `path` as a hash, or `None` when it cannot be read (missing, a
/// dangling symlink, no permission).
fn fingerprint(path: &Path) -> Option<u64> {
    let bytes = std::fs::read(path).ok()?;
    let mut h = DefaultHasher::new();
    bytes.hash(&mut h);
    Some(h.finish())
}

/// The debounce state consumes observations, independently of thread scheduling.
struct Debounce {
    handled: Vec<Option<u64>>,
    seen: Vec<Option<u64>>,
    since: Instant,
}

impl Debounce {
    fn new(initial: Vec<Option<u64>>, now: Instant) -> Self {
        Self {
            seen: initial.clone(),
            handled: initial,
            since: now,
        }
    }

    fn observe(
        &mut self,
        current: Vec<Option<u64>>,
        now: Instant,
        settle: Duration,
    ) -> Option<Vec<usize>> {
        if current != self.seen {
            self.seen = current;
            self.since = now;
            return None;
        }
        if self.seen == self.handled || now.saturating_duration_since(self.since) < settle {
            return None;
        }
        let changed = self
            .seen
            .iter()
            .zip(&self.handled)
            .enumerate()
            .filter_map(|(i, (seen, handled))| (seen != handled).then_some(i))
            .collect();
        Some(changed)
    }

    fn acknowledge(&mut self, handled: bool) {
        if handled {
            self.handled.clone_from(&self.seen);
        }
    }
}

/// Watch `paths` on a thread of its own and call `on_change` with the files that
/// changed, once they have settled (see the module documentation).
pub fn spawn(
    paths: Vec<PathBuf>,
    timing: Timing,
    on_change: impl Fn(&[PathBuf]) + Send + 'static,
) -> std::io::Result<Watcher> {
    spawn_acknowledged(paths, timing, move |changed, reply| {
        on_change(changed);
        let _ = reply.send(true);
    })
}

/// A successful reload or permanent rejection consumes the observed
/// fingerprint. A temporary conflict needs another attempt at the same files.
pub fn handled(result: &anyhow::Result<u64>) -> bool {
    !result
        .as_ref()
        .is_err_and(|error| error.is::<crate::reload::Transient>())
}

/// Keep at most one reload outstanding. Preserve the observed contents until
/// its matching acknowledgment arrives, then compare the latest files again.
/// Send the result of [`handled`] for each attempt. A retry request or
/// dropped reply leaves the observed contents pending.
pub fn spawn_acknowledged(
    paths: Vec<PathBuf>,
    timing: Timing,
    on_change: impl Fn(&[PathBuf], tokio::sync::oneshot::Sender<bool>) + Send + 'static,
) -> std::io::Result<Watcher> {
    spawn_dynamic(Paths::new(paths), timing, on_change)
}

/// Reload replaces the complete watch list after validation. Paths retain
/// their symlink spelling so projected volume swaps stay visible.
#[derive(Clone, Default)]
pub struct Paths(Arc<parking_lot::Mutex<Vec<PathBuf>>>);

impl Paths {
    pub fn new(paths: Vec<PathBuf>) -> Self {
        Self(Arc::new(parking_lot::Mutex::new(paths)))
    }
    pub fn current(&self) -> Vec<PathBuf> {
        self.0.lock().clone()
    }
    pub(crate) fn replace(&self, paths: Vec<PathBuf>) {
        *self.0.lock() = paths;
    }
}

pub fn spawn_dynamic(
    watch: Paths,
    timing: Timing,
    on_change: impl Fn(&[PathBuf], tokio::sync::oneshot::Sender<bool>) + Send + 'static,
) -> std::io::Result<Watcher> {
    spawn_with_key(watch, timing, None, on_change)
}

impl From<Vec<PathBuf>> for Paths {
    fn from(paths: Vec<PathBuf>) -> Self {
        Self::new(paths)
    }
}

// A reload can replace the watched paths. Keep observations paired with
// the paths sampled before publication, even if the list is reordered.
struct Snapshot {
    paths: Vec<PathBuf>,
    hashes: Vec<Option<u64>>,
}

/// Synchronize the polling baseline with reloads initiated outside the watcher.
/// Remember a rejected sealing file too, so restoring the old one triggers a retry.
pub struct ReloadObserver {
    paths: Paths,
    key: Option<(PathBuf, crate::settings::secrets::Sealing, PathBuf)>,
    handled: parking_lot::Mutex<Option<Snapshot>>,
}

impl ReloadObserver {
    fn fingerprints(&self, paths: &[PathBuf], handled: bool) -> Vec<Option<u64>> {
        paths
            .iter()
            .map(|p| match &self.key {
                Some((path, sealing, data)) if path == p => {
                    sealing.watch_fingerprint(data, handled)
                }
                _ => fingerprint(p),
            })
            .collect()
    }

    pub(crate) fn reload(
        &self,
        publish: impl FnOnce() -> anyhow::Result<u64>,
    ) -> anyhow::Result<u64> {
        let paths = self.paths.current();
        let mut snapshot = self.fingerprints(&paths, true);
        let result = publish();
        let mut key_changed = false;
        // A rejected SIGHUP has no watcher reply. Record the actual attempted
        // bytes even if the file reverted while validation was running.
        if let Some((path, sealing, data)) = &self.key {
            for (p, observed) in paths.iter().zip(&mut snapshot) {
                if p == path {
                    let latest = sealing.watch_fingerprint(data, true);
                    key_changed |= *observed != latest;
                    *observed = latest;
                }
            }
        }
        if result.is_ok() || key_changed {
            *self.handled.lock() = Some(Snapshot {
                paths,
                hashes: snapshot,
            });
        }
        result
    }

    fn observe(
        &self,
        paths: &mut Vec<PathBuf>,
        pending: &mut Debounce,
        now: Instant,
        settle: Duration,
    ) -> Option<Vec<usize>> {
        // Apply this after a queued watcher reply so the latest attempt wins.
        if let Some(handled) = self.handled.lock().take() {
            *paths = handled.paths;
            *pending = Debounce::new(handled.hashes, now);
        }
        let current = self.paths.current();
        if current != *paths {
            // Preserve observations for surviving paths. Recheck new
            // paths once to cover edits between staging and publication.
            let old: std::collections::HashMap<_, _> =
                paths.iter().zip(pending.handled.iter().copied()).collect();
            let initial = current
                .iter()
                .map(|p| old.get(p).copied().flatten())
                .collect();
            *pending = Debounce::new(initial, now);
            *paths = current;
        }
        pending.observe(self.fingerprints(paths, false), now, settle)
    }
}

/// A sealing file has its own bounded, zeroizing reader. Never pass that
/// path through the generic configuration reader, even on the first poll.
pub fn spawn_with_key(
    paths: impl Into<Paths>,
    timing: Timing,
    key: Option<(PathBuf, crate::settings::secrets::Sealing, PathBuf)>,
    on_change: impl Fn(&[PathBuf], tokio::sync::oneshot::Sender<bool>) + Send + 'static,
) -> std::io::Result<Watcher> {
    let observer = Arc::new(ReloadObserver {
        paths: paths.into(),
        key,
        handled: Default::default(),
    });
    let watched = observer.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    // the state to compare with is the one when this returns
    let mut paths = watched.paths.current();
    let handled = watched.fingerprints(&paths, true);
    let handle = std::thread::Builder::new()
        .name("config-watch".into())
        .spawn(move || {
            use tokio::sync::oneshot::{self, error::TryRecvError};
            let mut pending = Debounce::new(handled, Instant::now());
            let mut reply: Option<oneshot::Receiver<bool>> = None;
            loop {
                std::thread::park_timeout(timing.interval);
                if flag.load(Ordering::Acquire) {
                    return;
                }
                if let Some(rx) = &mut reply {
                    match rx.try_recv() {
                        Err(TryRecvError::Empty) => continue,
                        outcome => pending.acknowledge(outcome.unwrap_or(false)),
                    }
                    reply = None;
                }
                if let Some(changed) =
                    watched.observe(&mut paths, &mut pending, Instant::now(), timing.settle)
                {
                    let changed: Vec<PathBuf> =
                        changed.into_iter().map(|i| paths[i].clone()).collect();
                    let (tx, rx) = oneshot::channel();
                    reply = Some(rx);
                    on_change(&changed, tx);
                }
            }
        })?;
    Ok(Watcher {
        observer,
        stop,
        handle: Some(handle),
    })
}

/// `serve --watch-config`: watch the configuration files the server was started with
/// and raise SIGHUP when they change. Call it after every SIGHUP listener is
/// registered, since SIGHUP without a listener ends the process.
#[cfg(unix)]
pub fn start(paths: Vec<PathBuf>) -> anyhow::Result<()> {
    let mut paths = paths;
    paths.sort();
    paths.dedup();
    if paths.is_empty() {
        tracing::warn!(
            target: "sparkles::config_watch",
            "--watch-config has nothing to watch: none of --settings, --model-config, \
             --auth-config, --backup-config, --rate-limit-config, --replication-config \
             or --peer-roster-file is given"
        );
        return Ok(());
    }
    for p in &paths {
        tracing::info!(target: "sparkles::config_watch", "watching {} for changes", p.display());
    }
    let w = spawn(paths, Timing::default(), |changed| {
        let names: Vec<String> = changed.iter().map(|p| p.display().to_string()).collect();
        tracing::info!(
            target: "sparkles::config_watch",
            "configuration changed ({}): reloading as on SIGHUP",
            names.join(", ")
        );
        if let Err(e) =
            rustix::process::kill_process(rustix::process::getpid(), rustix::process::Signal::HUP)
        {
            tracing::error!(
                target: "sparkles::config_watch",
                "cannot raise SIGHUP for the reload: {}",
                std::io::Error::from(e)
            );
        }
    })?;
    w.detach();
    Ok(())
}

/// Without Unix there is no SIGHUP reload to run.
#[cfg(not(unix))]
pub fn start(paths: Vec<PathBuf>) -> anyhow::Result<()> {
    let _ = paths;
    anyhow::bail!("--watch-config needs a Unix platform")
}

#[cfg(test)]
mod tests {
    #[test]
    fn reload_remaps_observations_when_includes_change() {
        let root = tempfile::tempdir().unwrap();
        let keep = root.path().join("keep");
        let old = root.path().join("old");
        let new = root.path().join("new");
        for path in [&keep, &old, &new] {
            std::fs::write(path, "before").unwrap();
        }
        let observer = ReloadObserver {
            paths: Paths::new(vec![keep.clone(), old]),
            key: None,
            handled: Default::default(),
        };
        let now = Instant::now();
        let mut paths = observer.paths.current();
        let mut pending = Debounce::new(observer.fingerprints(&paths, true), now);
        std::fs::write(&keep, "after").unwrap();
        observer
            .reload(|| {
                observer.paths.replace(vec![new.clone(), keep.clone()]);
                Ok(1)
            })
            .unwrap();
        assert_eq!(
            observer.observe(&mut paths, &mut pending, now, SETTLE),
            None
        );
        assert_eq!(paths, [new, keep]);
        assert_eq!(
            observer.observe(&mut paths, &mut pending, now + SETTLE, SETTLE),
            Some(vec![0])
        );
    }

    #[cfg(all(feature = "backup", unix))]
    #[test]
    fn signal_reload_then_rollback_before_the_next_poll() {
        use crate::settings::secrets::Sealing;
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        let key = root.path().join("key");
        let config = root.path().join("config");
        std::fs::write(&key, "01".repeat(32)).unwrap();
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::write(&config, "before").unwrap();
        let sealing = Sealing::start(Some(&format!("file:{}", key.display())), &data).unwrap();
        let observer = ReloadObserver {
            paths: Paths::new(vec![key.clone(), config.clone()]),
            key: Some((key.clone(), sealing.clone(), data.clone())),
            handled: Default::default(),
        };
        let now = Instant::now();
        let mut paths = observer.paths.current();
        let mut pending = Debounce::new(observer.fingerprints(&paths, true), now);
        std::fs::write(&config, "after").unwrap();
        observer
            .reload(|| {
                std::fs::write(&key, "02".repeat(32))?;
                sealing.publish(sealing.stage_reload(&data)?);
                std::fs::write(&key, "01".repeat(32))?;
                Ok(1)
            })
            .unwrap();
        std::fs::write(&config, "before").unwrap();
        assert_eq!(
            observer.observe(&mut paths, &mut pending, now, SETTLE),
            None
        );
        assert_eq!(
            observer.observe(&mut paths, &mut pending, now + SETTLE, SETTLE),
            Some(vec![0, 1])
        );
    }

    #[cfg(all(feature = "backup", unix))]
    #[test]
    fn rejected_signal_reload_then_rollback_before_the_next_poll() {
        use crate::settings::secrets::Sealing;
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        let key = root.path().join("key");
        let original = "01".repeat(32);
        std::fs::write(&key, &original).unwrap();
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
        let sealing = Sealing::start(Some(&format!("file:{}", key.display())), &data).unwrap();
        let observer = ReloadObserver {
            paths: Paths::new(vec![key.clone()]),
            key: Some((key.clone(), sealing.clone(), data.clone())),
            handled: Default::default(),
        };
        for replacement in [Some("malformed"), None] {
            let now = Instant::now();
            let mut paths = observer.paths.current();
            let mut pending = Debounce::new(observer.fingerprints(&paths, true), now);
            let result = observer.reload(|| {
                if let Some(value) = replacement {
                    std::fs::write(&key, value)?;
                } else {
                    std::fs::remove_file(&key)?;
                }
                let attempt = sealing.stage_reload(&data);
                // Even a rollback before the reload returns must be detected.
                std::fs::write(&key, &original)?;
                std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600))?;
                sealing.publish(attempt?);
                Ok(1)
            });
            assert!(result.is_err());
            assert!(sealing.rejected());
            assert_eq!(
                observer.observe(&mut paths, &mut pending, now, SETTLE),
                None
            );
            assert_eq!(
                observer.observe(&mut paths, &mut pending, now + SETTLE, SETTLE),
                Some(vec![0])
            );
            observer
                .reload(|| {
                    sealing.publish(sealing.stage_reload(&data)?);
                    Ok(1)
                })
                .unwrap();
            assert!(!sealing.rejected());
            assert_eq!(
                observer.observe(&mut paths, &mut pending, now + SETTLE * 2, SETTLE),
                None
            );
        }
    }

    fn fingerprints(paths: &[PathBuf]) -> Vec<Option<u64>> {
        paths.iter().map(|p| fingerprint(p)).collect()
    }

    use super::*;
    use std::sync::Mutex;

    const FAST: Timing = Timing {
        interval: Duration::from_millis(20),
        settle: Duration::from_millis(150),
    };

    type Calls = Arc<Mutex<Vec<Vec<PathBuf>>>>;

    fn watch(paths: Vec<PathBuf>) -> (Watcher, Calls) {
        let calls: Calls = Arc::default();
        let c = calls.clone();
        let w = spawn(paths, FAST, move |changed| {
            c.lock().unwrap().push(changed.to_vec())
        })
        .unwrap();
        (w, calls)
    }

    /// Wait until `calls` has `n` entries (or fail after 5 s), then a while longer
    /// to see that no more arrive.
    fn expect_calls(calls: &Calls, n: usize) -> Vec<Vec<PathBuf>> {
        let t0 = Instant::now();
        while calls.lock().unwrap().len() < n {
            assert!(t0.elapsed() < Duration::from_secs(5), "no reload");
            std::thread::sleep(Duration::from_millis(10));
        }
        std::thread::sleep(FAST.settle * 4);
        let c = calls.lock().unwrap().clone();
        assert_eq!(c.len(), n, "{c:?}");
        c
    }

    /// The layout kubelet writes for a ConfigMap volume: the visible file is a
    /// symlink to `..data/<name>`, and `..data` a symlink to a timestamped directory
    /// that an update replaces by renaming a new symlink over `..data`.
    #[cfg(unix)]
    struct ConfigMapDir {
        root: PathBuf,
        version: usize,
    }

    #[cfg(unix)]
    impl ConfigMapDir {
        fn new(root: &Path, files: &[(&str, &str)]) -> ConfigMapDir {
            let mut d = ConfigMapDir {
                root: root.to_path_buf(),
                version: 0,
            };
            d.update(files);
            for (name, _) in files {
                std::os::unix::fs::symlink(Path::new("..data").join(name), root.join(name))
                    .unwrap();
            }
            d
        }

        fn update(&mut self, files: &[(&str, &str)]) {
            self.version += 1;
            let dir = format!("..2026_10_10_00_00_0{}.000", self.version);
            std::fs::create_dir(self.root.join(&dir)).unwrap();
            for (name, body) in files {
                std::fs::write(self.root.join(&dir).join(name), body).unwrap();
            }
            let tmp = self.root.join("..data_tmp");
            std::os::unix::fs::symlink(&dir, &tmp).unwrap();
            std::fs::rename(&tmp, self.root.join("..data")).unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn configmap_symlink_swap_reloads_once() {
        let d = tempfile::tempdir().unwrap();
        let mut cm = ConfigMapDir::new(
            d.path(),
            &[("settings.json", "{}"), ("models.json", "{\"models\":{}}")],
        );
        let settings = d.path().join("settings.json");
        let (_w, calls) = watch(vec![settings.clone(), d.path().join("models.json")]);
        std::thread::sleep(FAST.interval * 3);
        assert!(
            calls.lock().unwrap().is_empty(),
            "a reload without a change"
        );
        cm.update(&[
            ("settings.json", "{\"defaults\":{}}"),
            ("models.json", "{\"models\":{}}"),
        ]);
        let c = expect_calls(&calls, 1);
        // only the file whose contents changed is named
        assert_eq!(c[0], vec![settings]);
    }

    #[test]
    fn writes_in_a_burst_give_one_reload() {
        let d = tempfile::tempdir().unwrap();
        let a = d.path().join("a.json");
        let b = d.path().join("b.json");
        let paths = [a.clone(), b.clone()];
        std::fs::write(&a, "1").unwrap();
        std::fs::write(&b, "1").unwrap();
        let start = Instant::now();
        let mut pending = Debounce::new(fingerprints(&paths), start);
        let mut last = start;
        // A poll may see just one file of a multi-file update. Logical instants
        // describe one burst without assuming the OS schedules sleeps on time.
        for i in 2..8 {
            let observed = start + FAST.interval * (i - 1);
            std::fs::write(&a, i.to_string()).unwrap();
            assert_eq!(
                pending.observe(fingerprints(&paths), observed, FAST.settle),
                None
            );
            std::fs::write(&b, i.to_string()).unwrap();
            last = observed + Duration::from_millis(5);
            assert_eq!(
                pending.observe(fingerprints(&paths), last, FAST.settle),
                None
            );
        }
        assert_eq!(
            pending.observe(
                fingerprints(&paths),
                last + FAST.settle - Duration::from_nanos(1),
                FAST.settle
            ),
            None
        );
        assert_eq!(
            pending.observe(fingerprints(&paths), last + FAST.settle, FAST.settle),
            Some(vec![0, 1])
        );
        pending.acknowledge(true);
        assert_eq!(
            pending.observe(fingerprints(&paths), last + FAST.settle * 4, FAST.settle),
            None
        );
        std::fs::write(&a, "later").unwrap();
        let later = last + FAST.settle * 5;
        assert_eq!(
            pending.observe(fingerprints(&paths), later, FAST.settle),
            None
        );
        assert_eq!(
            pending.observe(fingerprints(&paths), later + FAST.settle, FAST.settle),
            Some(vec![0])
        );
        pending.acknowledge(true);
        assert_eq!(
            pending.observe(fingerprints(&paths), later + FAST.settle * 2, FAST.settle),
            None
        );
    }

    #[test]
    fn same_contents_rewritten_is_no_change() {
        let d = tempfile::tempdir().unwrap();
        let a = d.path().join("a.json");
        std::fs::write(&a, "same").unwrap();
        let start = Instant::now();
        let mut pending = Debounce::new(fingerprints(std::slice::from_ref(&a)), start);
        std::fs::write(&a, "same").unwrap();
        assert_eq!(
            pending.observe(
                fingerprints(std::slice::from_ref(&a)),
                start + FAST.settle * 4,
                FAST.settle
            ),
            None
        );
        let (_w, calls) = watch(vec![a.clone()]);
        // Publishing a fully written replacement is atomic. A non-atomic truncate
        // paused longer than settle would legitimately be a separate change.
        let tmp = d.path().join("a.json.tmp");
        std::fs::write(&tmp, "same").unwrap();
        std::fs::rename(&tmp, &a).unwrap();
        std::thread::sleep(FAST.settle * 4);
        assert!(calls.lock().unwrap().is_empty());
    }

    #[test]
    fn a_change_needs_another_observation_even_without_a_settle_delay() {
        let start = Instant::now();
        let mut pending = Debounce::new(vec![Some(1)], start);
        assert_eq!(pending.observe(vec![Some(2)], start, Duration::ZERO), None);
        assert_eq!(
            pending.observe(vec![Some(2)], start, Duration::ZERO),
            Some(vec![0])
        );
        pending.acknowledge(true);
        assert_eq!(pending.observe(vec![Some(2)], start, Duration::ZERO), None);
    }

    #[test]
    fn transient_reload_retries_the_same_contents_until_acknowledged() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings");
        let (tx, rx) = std::sync::mpsc::channel();
        let _watch = spawn_acknowledged(vec![path.clone()], FAST, move |_, ack| {
            tx.send(ack).unwrap();
        })
        .unwrap();
        std::fs::write(path, "changed").unwrap();
        let wait = Duration::from_secs(3);
        let first = rx.recv_timeout(wait).unwrap();
        assert!(rx.recv_timeout(FAST.interval * 3).is_err());
        first.send(false).unwrap();
        rx.recv_timeout(wait).unwrap().send(true).unwrap();
        assert!(rx.recv_timeout(FAST.settle * 2).is_err());
    }

    #[cfg(feature = "auth")]
    #[tokio::test]
    async fn invalid_policy_is_tried_once_but_role_contention_retries_unchanged_files() {
        use crate::{auth, reload::Sources, state::AppState};
        use tokio::time::timeout;
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("auth.toml");
        let wait = Duration::from_secs(3);
        std::fs::write(&path, "version = 1\nrealm = 'before'").unwrap();
        let mut st = AppState::new(root.path(), Default::default(), wait).unwrap();
        st.auth = auth::load(Some(&path), root.path(), "127.0.0.1", false).unwrap();
        let st = Arc::new(st);
        let auth = st.auth.as_ref().unwrap();
        let mut src = Sources::default();
        src.replication.replica_of = Some("http://127.0.0.1:9".into());
        src.replication.replicate = vec!["demo".into()];
        let src = Arc::new(src);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let _watch = spawn_acknowledged(vec![path.clone()], FAST, move |_, ack| {
            tx.send(ack).unwrap();
        })
        .unwrap();
        std::fs::write(&path, "version = 2").unwrap();
        let ack = timeout(wait, rx.recv()).await.unwrap().unwrap();
        let result = src.clone().reload(st.clone()).await;
        assert!(result.is_err());
        ack.send(handled(&result)).unwrap();
        assert!(timeout(FAST.settle * 2, rx.recv()).await.is_err());
        assert_eq!(auth.metrics.reloads[1].load(Ordering::Relaxed), 1);
        assert_eq!(auth.policy().realm, "before");

        let busy = st.replication.try_lock_role("demo").unwrap();
        std::fs::write(&path, "version = 1\nrealm = 'after'").unwrap();
        let ack = timeout(wait, rx.recv()).await.unwrap().unwrap();
        let result = src.clone().reload(st.clone()).await;
        assert!(result.is_err());
        drop(busy);
        ack.send(handled(&result)).unwrap();
        let retry = timeout(wait, rx.recv()).await.unwrap().unwrap();
        let result = src.reload(st.clone()).await;
        retry.send(handled(&result)).unwrap();
        assert_eq!(result.unwrap(), 1);
        assert_eq!(auth.policy().realm, "after");
        assert!(timeout(FAST.settle * 2, rx.recv()).await.is_err());
        st.stop_tasks();
    }

    #[test]
    fn a_file_that_appears_or_goes_is_a_change() {
        let d = tempfile::tempdir().unwrap();
        let a = d.path().join("a.json");
        let (_w, calls) = watch(vec![a.clone()]);
        let ready = d.path().join("ready.json");
        std::fs::write(&ready, "{}").unwrap();
        std::fs::rename(&ready, &a).unwrap();
        expect_calls(&calls, 1);
        std::fs::remove_file(&a).unwrap();
        expect_calls(&calls, 2);
    }

    #[test]
    fn dropping_the_watcher_stops_it() {
        let d = tempfile::tempdir().unwrap();
        let a = d.path().join("a.json");
        std::fs::write(&a, "1").unwrap();
        let (w, calls) = watch(vec![a.clone()]);
        drop(w);
        std::thread::sleep(FAST.interval * 2);
        std::fs::write(&a, "2").unwrap();
        std::thread::sleep(FAST.settle * 4);
        assert!(calls.lock().unwrap().is_empty());
    }
}

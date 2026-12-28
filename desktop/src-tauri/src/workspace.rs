use crate::server::{SHUTDOWN_WAIT, Server, Session};
use anyhow::{Context, Result, ensure};
use axum::Router;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

#[derive(Serialize, Deserialize)]
struct Recent {
    version: u32,
    paths: Vec<PathBuf>,
}

impl Recent {
    fn read(file: &Path) -> Result<Self> {
        let history: Self = match fs::read(file) {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self {
                version: 1,
                paths: vec![],
            },
            Err(e) => return Err(e.into()),
        };
        ensure!(
            history.version == 1,
            "Unsupported recent workspaces version"
        );
        Ok(history)
    }

    fn record(&mut self, path: &Path, file: &Path) -> Result<()> {
        self.paths.retain(|p| p != path);
        self.paths.insert(0, path.to_owned());
        self.paths.truncate(10);
        let dir = file.parent().unwrap();
        fs::create_dir_all(dir)?;
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer(&mut tmp, self)?;
        tmp.persist(file)?;
        Ok(())
    }
}

pub struct View {
    pub path: PathBuf,
    pub dataset: Option<String>,
    pub pending: Vec<PathBuf>,
    pub zoom: i32,
}

impl View {
    pub fn select(&mut self, dataset: Option<String>) -> Vec<PathBuf> {
        self.dataset = dataset;
        if self.dataset.is_some() {
            std::mem::take(&mut self.pending)
        } else {
            vec![]
        }
    }
}

pub struct Workspaces {
    history: PathBuf,
    recent: Recent,
    servers: HashMap<PathBuf, Server>,
    draining: HashMap<PathBuf, Server>,
    pub views: HashMap<String, View>,
    pub last_focused: Option<String>,
    next: u64,
}

impl Workspaces {
    pub fn new(history: PathBuf) -> Result<Self> {
        Ok(Self {
            recent: Recent::read(&history)?,
            history,
            servers: HashMap::new(),
            draining: HashMap::new(),
            views: HashMap::new(),
            last_focused: None,
            next: 0,
        })
    }

    pub fn recent(&self) -> &[PathBuf] {
        &self.recent.paths
    }

    pub fn open(
        &mut self,
        path: &Path,
        assets: Router,
        bridge: Router,
    ) -> Result<(String, Session)> {
        let path = path.canonicalize()?;
        ensure!(path.is_dir(), "Expected a Sparkles data directory");
        self.finish_close(&path, SHUTDOWN_WAIT)?;
        // Never replace or shut down a working catalog on an unsuccessful open.
        if !self.servers.contains_key(&path) {
            let server = Server::open(path.clone(), assets, bridge)?;
            self.servers.insert(path.clone(), server);
        }
        let session = self.servers[&path].session.clone();
        self.next += 1;
        let label = format!("workbench-{}", self.next);
        self.views.insert(
            label.clone(),
            View {
                path,
                dataset: None,
                pending: vec![],
                zoom: 100,
            },
        );
        Ok((label, session))
    }

    fn finish_close(&mut self, path: &Path, timeout: Duration) -> Result<()> {
        if let Some(server) = self.draining.get(path) {
            let result = server
                .completion(timeout)
                .context("Workspace is still shutting down. Try opening it again shortly.")?;
            self.draining.remove(path);
            result?;
        }
        Ok(())
    }

    pub fn remember(&mut self, label: &str) -> Result<()> {
        let view = self.views.get(label).context("Window already closed")?;
        self.recent.record(&view.path, &self.history)
    }

    pub fn session(&self, label: &str) -> Option<&Session> {
        Some(&self.servers.get(&self.views.get(label)?.path)?.session)
    }

    pub fn close(&mut self, label: &str) {
        let Some(view) = self.views.remove(label) else {
            return;
        };
        if !self.views.values().any(|v| v.path == view.path)
            && let Some(mut server) = self.servers.remove(&view.path)
        {
            server.stop();
            self.draining.insert(view.path, server);
        }
    }

    // Mark every workspace draining before waiting, so they shut down in parallel.
    pub fn shutdown(&mut self) -> Result<()> {
        self.views.clear();
        for (path, mut server) in self.servers.drain() {
            server.stop();
            self.draining.insert(path, server);
        }
        self.reap(SHUTDOWN_WAIT)?;
        ensure!(
            self.draining.is_empty(),
            "Timed out closing {:?}",
            self.draining.keys()
        );
        Ok(())
    }

    pub fn reap(&mut self, timeout: Duration) -> Result<()> {
        let deadline = Instant::now() + timeout;
        let mut errors = Vec::new();
        self.draining.retain(|path, server| {
            match server.completion(deadline.saturating_duration_since(Instant::now())) {
                None => true,
                Some(result) => {
                    if let Err(e) = result {
                        errors.push(format!("{}: {e:#}", path.display()));
                    }
                    false
                }
            }
        });
        ensure!(errors.is_empty(), "{}", errors.join("\n"));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recents_are_bounded_unique_and_versioned() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("recent.json");
        let mut history = Recent::read(&file)?;
        for i in (0..12).chain([4]) {
            history.record(&dir.path().join(i.to_string()), &file)?;
        }
        let paths = Recent::read(&file)?.paths;
        assert_eq!(paths.len(), 10);
        assert_eq!(paths[0], dir.path().join("4"));
        assert_eq!(paths[1], dir.path().join("11"));
        assert_eq!(paths[9], dir.path().join("2"));
        fs::write(&file, r#"{"version":2,"paths":[]}"#)?;
        assert!(Recent::read(&file).is_err());
        Ok(())
    }

    #[test]
    fn switching_preserves_open_views_and_releases_last_handle() -> Result<()> {
        let root = tempfile::tempdir()?;
        let a = root.path().join("a");
        let b = root.path().join("b");
        fs::create_dir(&a)?;
        fs::create_dir(&b)?;
        let history = root.path().join("recent.json");
        let mut work = Workspaces::new(history.clone())?;
        let (one, first) = work.open(&a, Router::new(), Router::new())?;
        work.remember(&one)?;
        let (two, shared) = work.open(&a.join("."), Router::new(), Router::new())?;
        assert_eq!(first.origin, shared.origin);
        assert!(work.open(&history, Router::new(), Router::new()).is_err());
        assert_eq!(work.recent(), &[a.canonicalize()?]);
        let (three, switched) = work.open(&b, Router::new(), Router::new())?;
        work.remember(&three)?;
        assert_ne!(first.origin, switched.origin);
        assert_ne!(first.token, switched.token);
        work.close(&one);
        assert!(work.draining.is_empty());
        assert_eq!(work.session(&two).unwrap().origin, first.origin);
        work.close(&two);
        assert_eq!(work.draining.len(), 1);
        assert!(work.session(&three).is_some());
        work.shutdown()?;
        Ok(())
    }

    #[test]
    fn immediate_reopen_waits_for_inflight_request_and_maintenance() -> Result<()> {
        use std::{io::Write, net::TcpStream, sync::mpsc};
        let root = tempfile::tempdir()?;
        let mut work = Workspaces::new(root.path().join("recent.json"))?;
        let (entered, running) = mpsc::channel();
        let bridge = Router::new().route(
            "/inflight",
            axum::routing::get(move || async move {
                entered.send(()).unwrap();
                std::future::pending::<()>().await
            }),
        );
        let (label, old) = work.open(root.path(), Router::new(), bridge)?;
        let host = old.origin.strip_prefix("http://").unwrap();
        let mut socket = TcpStream::connect(host)?;
        write!(
            socket,
            "GET /inflight HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer {}\r\n\r\n",
            old.token
        )?;
        running.recv_timeout(Duration::from_secs(5))?;
        work.close(&label);
        work.reap(Duration::ZERO)?;
        assert_eq!(work.draining.len(), 1, "lost the completion handle");
        let (_, new) = work.open(root.path(), Router::new(), Router::new())?;
        assert_ne!(old.token, new.token);
        assert!(work.draining.is_empty());
        work.shutdown()
    }

    #[test]
    fn overdue_maintenance_keeps_the_workspace_draining_until_catalog_release() -> Result<()> {
        use std::sync::mpsc;
        let root = tempfile::tempdir()?;
        let path = root.path().canonicalize()?;
        let mut work = Workspaces::new(path.join("recent.json"))?;
        let (label, _) = work.open(&path, Router::new(), Router::new())?;
        let (start, started) = mpsc::channel();
        let (release, resume) = mpsc::channel();
        let state = work.servers[&path].state.upgrade().unwrap();
        state.start_task("maintenance", "main", move |_| {
            start.send(()).unwrap();
            let _ = resume.recv_timeout(SHUTDOWN_WAIT * 2);
            Ok(String::new())
        });
        started.recv_timeout(SHUTDOWN_WAIT)?;
        drop(state);
        work.close(&label);
        work.reap(sparkles_runtime::shutdown::CANCEL_WAIT + Duration::from_secs(1))?;
        assert!(work.draining.contains_key(&path));
        let refused = work.finish_close(&path, Duration::ZERO).unwrap_err();
        assert!(refused.to_string().contains("still shutting down"));
        assert!(work.draining.contains_key(&path));
        release.send(())?;
        let failure = work.reap(SHUTDOWN_WAIT).unwrap_err();
        assert!(
            failure.to_string().contains("shutdown deadline elapsed"),
            "{failure}"
        );
        assert!(work.draining.is_empty());
        work.open(&path, Router::new(), Router::new())?;
        work.shutdown()
    }
}

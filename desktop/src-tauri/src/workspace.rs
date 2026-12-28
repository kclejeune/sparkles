use crate::server::{Server, Session};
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
    pub loaded: bool,
    pub pending: Vec<PathBuf>,
    pub zoom: i32,
}

pub struct Workspaces {
    history: PathBuf,
    recent: Recent,
    servers: HashMap<PathBuf, Server>,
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
                loaded: false,
                pending: vec![],
                zoom: 100,
            },
        );
        Ok((label, session))
    }

    pub fn remember(&mut self, label: &str) -> Result<()> {
        let view = self.views.get(label).context("Window already closed")?;
        self.recent.record(&view.path, &self.history)
    }

    pub fn session(&self, label: &str) -> Option<&Session> {
        Some(&self.servers.get(&self.views.get(label)?.path)?.session)
    }

    pub fn close(&mut self, label: &str) -> Option<Server> {
        let view = self.views.remove(label)?;
        if self.views.values().any(|v| v.path == view.path) {
            return None;
        }
        self.servers.remove(&view.path)
    }

    pub fn take_all(&mut self) -> Vec<Server> {
        self.views.clear();
        self.servers.drain().map(|(_, s)| s).collect()
    }
}

pub fn shutdown(mut servers: Vec<Server>) {
    let deadline = Instant::now() + Duration::from_secs(8);
    for server in &mut servers {
        server.stop();
    }
    for server in servers {
        if let Err(e) = server.wait(deadline.saturating_duration_since(Instant::now())) {
            eprintln!("{}: {e}", server.path.display());
        }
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
        assert!(work.close(&one).is_none());
        assert_eq!(work.session(&two).unwrap().origin, first.origin);
        shutdown(vec![work.close(&two).unwrap()]);
        assert!(work.session(&three).is_some());
        shutdown(work.take_all());
        Ok(())
    }
}

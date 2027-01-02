use crate::server::{Grant, SHUTDOWN_WAIT, Server, Session};
use anyhow::{Context, Result, ensure};
use axum::Router;
use serde::{Deserialize, Serialize};
use sparkles_runtime::config::{
    Documents, deployment,
    launch::{Launch, Target},
    layout::Layout,
    session::DesktopOwner,
};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Recent {
    pub(crate) version: u32,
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
        if !dir.try_exists()? {
            sparkles_client::credentials::private::directory(dir)?;
        }
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer(&mut tmp, self)?;
        tmp.persist(file)?;
        Ok(())
    }
}

// A shared view has no replayable catalog launch. New Window must renew
// the original owner's generation, even if its directory is now unlocked.
#[derive(Clone)]
pub enum WindowRequest {
    // A folder chosen during reset keeps the confirmed history layout without
    // changing how the deployment resolves its other instances.
    Launch(Launch, Option<Layout>),
    Shared {
        owner: DesktopOwner,
        dataset: Option<String>,
    },
}

pub(crate) fn effective_layout(req: &Launch) -> Result<Layout> {
    if req
        .choices
        .get(&req.selected.name)
        .is_some_and(|c| c.target == req.selected.target)
    {
        let instances = deployment::client(&mut Documents::read(&req.config)?, false)?;
        let instance = instances
            .entries
            .get(&req.selected.name)
            .context("instance disappeared")?;
        return Ok(instance.layout(req.layout));
    }
    Ok(req.layout)
}

pub struct View {
    history: Option<PathBuf>,
    pub request: Option<WindowRequest>,
    pub title: Option<String>,
    path: PathBuf,
    pub dataset: Option<String>,
    pub pending: Vec<PathBuf>,
    pub zoom: i32,
    pub plan: Option<crate::reset::Plan>,
    pub selection: u64,
}

impl View {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            history: None,
            request: None,
            title: None,
            dataset: None,
            pending: vec![],
            zoom: 100,
            plan: None,
            selection: 0,
        }
    }

    pub fn launch(&self) -> Option<&Launch> {
        match self.request.as_ref()? {
            WindowRequest::Launch(request, _) => Some(request),
            WindowRequest::Shared { .. } => None,
        }
    }

    pub fn select(&mut self, dataset: Option<String>) -> Vec<PathBuf> {
        if self.dataset != dataset {
            self.selection += 1;
            self.plan = None;
        }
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
    histories: HashMap<PathBuf, Recent>,
    servers: HashMap<PathBuf, Server>,
    draining: HashMap<PathBuf, Server>,
    shutdown: Option<Shutdown>,
    pub views: HashMap<String, View>,
    pub last_focused: Option<String>,
    pub frozen: bool,
    next: u64,
}

impl Workspaces {
    pub fn new(history: PathBuf) -> Result<Self> {
        Ok(Self {
            histories: HashMap::from([(history.clone(), Recent::read(&history)?)]),
            history,
            servers: HashMap::new(),
            draining: HashMap::new(),
            shutdown: None,
            views: HashMap::new(),
            last_focused: None,
            frozen: false,
            next: 0,
        })
    }

    pub fn check_local(&self, path: &Path) -> Result<Arc<sparkles_runtime::state::AppState>> {
        let s = self
            .servers
            .get(path)
            .and_then(|server| server.state.upgrade())
            .context("closed workspace")?;
        ensure!(
            s.data_dir == path
                && s.unavailable_datasets().is_empty()
                && s.catalog.list().iter().all(|d| !d.attached
                    && d.path.as_ref() == Some(&path.join("databases").join(&d.name))),
            "unavailable or mounted datasets"
        );
        sparkles_runtime::config::launch::recovery::verify_open(path, &s.catalog)?;
        Ok(s)
    }

    pub fn freeze(&mut self, path: &Path) -> Result<Server> {
        ensure!(!self.frozen && self.shutdown.is_none(), "busy");
        let server = self.servers.remove(path).context("workspace closed")?;
        self.frozen = true;
        self.views.retain(|_, v| v.path != path);
        Ok(server)
    }

    pub fn retain_draining(&mut self, path: PathBuf, server: Server) {
        self.draining.insert(path, server);
    }

    pub fn clear_history(&mut self, history: &Path) {
        if let Some(recent) = self.histories.get_mut(history) {
            recent.paths.clear();
        }
    }

    pub fn recent(&self) -> &[PathBuf] {
        &self.histories[&self.history].paths
    }

    #[cfg(test)]
    pub fn open(
        &mut self,
        path: &Path,
        assets: Router,
        bridge: Router,
    ) -> Result<(String, Session, Grant)> {
        self.open_target(Target::Catalog(path.into()), assets, bridge)
    }

    pub fn open_target(
        &mut self,
        target: Target,
        assets: Router,
        bridge: Router,
    ) -> Result<(String, Session, Grant)> {
        ensure!(
            !self.frozen && self.shutdown.is_none(),
            "Sparkles is shutting down"
        );
        let path = match &target {
            Target::Catalog(path) => {
                let path = path.canonicalize()?;
                ensure!(path.is_dir(), "Expected a Sparkles data directory");
                path
            }
            // Real catalog keys are always absolute. Remote and store views
            // have private listeners and cannot alias an embedded workspace.
            _ => PathBuf::from(format!("private-{}", self.next)),
        };
        self.finish_close(&path, SHUTDOWN_WAIT)?;
        if !self.servers.contains_key(&path) {
            let server = match target {
                Target::Catalog(_) => Server::open(path.clone(), assets, bridge)?,
                other => Server::start(other, assets, bridge)?,
            };
            self.servers.insert(path.clone(), server);
        }
        self.add_window(path)
    }

    pub fn open_shared(
        &mut self,
        owner: DesktopOwner,
        dataset: Option<String>,
        assets: Router,
        view: Router,
    ) -> Result<(String, Session, Grant)> {
        ensure!(
            !self.frozen && self.shutdown.is_none(),
            "Sparkles is shutting down"
        );
        let path = PathBuf::from(format!("private-{}", self.next));
        let server = Server::shared(owner.clone(), assets, view)?;
        self.servers.insert(path.clone(), server);
        let opened = self.add_window(path)?;
        self.views.get_mut(&opened.0).unwrap().request =
            Some(WindowRequest::Shared { owner, dataset });
        Ok(opened)
    }

    fn add_window(&mut self, path: PathBuf) -> Result<(String, Session, Grant)> {
        let session = self.servers[&path].session.clone();
        self.next += 1;
        let label = format!("workbench-{}", self.next);
        // A view keeps one catalog for its lifetime. A new window, even on
        // a shared listener, always receives a new generation and secret.
        let grant = session.grant(&label, self.next)?;
        self.views.insert(label.clone(), View::new(path));
        Ok((label, session, grant))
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
        if !view.path.is_absolute() {
            return Ok(());
        }
        ensure!(!self.frozen, "recovery in progress");
        let history = match &view.request {
            Some(WindowRequest::Launch(_, Some(layout))) => layout.desktop()?.history,
            Some(WindowRequest::Launch(req, None)) => effective_layout(req)?.desktop()?.history,
            _ => self.history.clone(),
        };
        if !self.histories.contains_key(&history) {
            self.histories
                .insert(history.clone(), Recent::read(&history)?);
        }
        self.histories
            .get_mut(&history)
            .unwrap()
            .record(&view.path, &history)?;
        self.views.get_mut(label).unwrap().history = Some(history.clone());
        self.history = history;
        Ok(())
    }

    pub fn focus(&mut self, label: String) -> bool {
        self.last_focused = Some(label.clone());
        if let Some(history) = self
            .views
            .get(&label)
            .and_then(|view| view.history.as_ref())
            && *history != self.history
        {
            self.history = history.clone();
            return true;
        }
        false
    }

    pub fn path(&self, label: &str) -> Option<&Path> {
        Some(&self.views.get(label)?.path)
    }

    pub fn session(&self, label: &str) -> Option<&Session> {
        Some(&self.servers.get(self.path(label)?)?.session)
    }

    pub fn exposure(&mut self, label: &str, enabled: bool) -> Result<()> {
        let view = self.views.get(label).context("Window already closed")?;
        let req = view.launch().context("No active workspace")?;
        ensure!(
            view.path.is_absolute(),
            "Sharing requires an embedded catalog"
        );
        if enabled {
            let selected = &req.selected;
            let Target::Catalog(path) = &selected.target else {
                anyhow::bail!("Sharing requires a catalog")
            };
            let expected = if selected.name == "desktop" {
                req.layout.desktop()?.workspace
            } else {
                let choice = req
                    .choices
                    .get(&selected.name)
                    .context("Select a named embedded instance to share it")?;
                ensure!(
                    choice.target == selected.target,
                    "Workspace selection changed"
                );
                path.clone()
            };
            ensure!(expected.canonicalize()? == view.path, "Workspace changed");
        }
        self.servers
            .get_mut(&view.path)
            .context("Workspace closed")?
            .exposure(enabled, &req.selected.name, req.layout)
    }

    pub fn close(&mut self, label: &str) {
        let Some(view) = self.views.remove(label) else {
            return;
        };
        self.servers[&view.path].session.revoke(label);
        if !self.views.values().any(|v| v.path == view.path)
            && let Some(mut server) = self.servers.remove(&view.path)
        {
            server.stop();
            self.draining.insert(view.path, server);
        }
    }

    /// Stop admission and transfer every server, including those whose last
    /// window already closed. The caller waits outside the application mutex.
    pub fn begin_shutdown(&mut self) -> Shutdown {
        if let Some(shutdown) = &self.shutdown {
            return shutdown.clone();
        }
        self.views.clear();
        for (path, mut server) in self.servers.drain() {
            server.stop();
            self.draining.insert(path, server);
        }
        let shutdown = Shutdown(Arc::new(Mutex::new(std::mem::take(&mut self.draining))));
        self.shutdown = Some(shutdown.clone());
        shutdown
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

/// An irrevocable Exit may race the ordinary quit worker. Both callers must
/// wait for the same catalogs, even after one takes the completion handles.
#[derive(Clone)]
#[must_use]
pub struct Shutdown(Arc<Mutex<HashMap<PathBuf, Server>>>);

impl Shutdown {
    pub fn wait(self, overdue: impl FnOnce()) -> Result<()> {
        // Hold only the drain lock while waiting. The event loop still needs
        // the workspace registry for window events during an ordinary quit.
        let mut servers = self.0.lock().unwrap();
        let deadline = Instant::now() + SHUTDOWN_WAIT;
        let mut notify = Some(overdue);
        let mut errors = Vec::new();
        for (path, server) in servers.drain() {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let result = match server.completion(remaining) {
                Some(result) => result,
                None => {
                    // The deadline is for notifying the user, never permission
                    // to end the process while a catalog is still owned.
                    if let Some(notify) = notify.take() {
                        notify();
                    }
                    server.join()
                }
            };
            if let Err(e) = result {
                errors.push(format!("{}: {e:#}", path.display()));
            }
        }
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
        let (one, first, first_grant) = work.open(&a, Router::new(), Router::new())?;
        work.remember(&one)?;
        let (two, shared, shared_grant) = work.open(&a.join("."), Router::new(), Router::new())?;
        assert_eq!(first.origin, shared.origin);
        assert_ne!(first_grant.generation, shared_grant.generation);
        assert_ne!(first_grant.capability, shared_grant.capability);
        assert!(work.open(&history, Router::new(), Router::new()).is_err());
        assert_eq!(work.recent(), &[a.canonicalize()?]);
        let (three, switched, _) = work.open(&b, Router::new(), Router::new())?;
        work.remember(&three)?;
        assert_eq!(work.path(&one), Some(a.canonicalize()?.as_path()));
        assert_eq!(work.path(&three), Some(b.canonicalize()?.as_path()));
        let reopened = Workspaces::new(history)?;
        assert_eq!(reopened.recent(), &[b.canonicalize()?, a.canonicalize()?]);
        assert_ne!(first.origin, switched.origin);
        assert_ne!(first.token, switched.token);
        work.close(&one);
        assert!(work.draining.is_empty());
        assert_eq!(work.session(&two).unwrap().origin, first.origin);
        work.close(&two);
        assert_eq!(work.draining.len(), 1);
        assert!(work.session(&three).is_some());
        work.begin_shutdown()
            .wait(|| panic!("unexpected shutdown timeout"))?;
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn sharing_follows_the_catalog_until_revocation_or_last_close() -> Result<()> {
        use sparkles_runtime::config::{
            layout::Layout,
            session::{Connection, select},
        };
        if std::env::var_os("SPARKLES_SHARING_TEST").is_none() {
            let home = tempfile::tempdir()?;
            let result = std::process::Command::new(std::env::current_exe()?)
                .args([
                    "--exact",
                    "workspace::tests::sharing_follows_the_catalog_until_revocation_or_last_close",
                    "--nocapture",
                ])
                .env("SPARKLES_SHARING_TEST", "1")
                .env("XDG_CONFIG_HOME", home.path().join("config"))
                .env("XDG_DATA_HOME", home.path().join("data"))
                .env_remove("SPARKLES_CONFIG")
                .output()?;
            assert!(
                result.status.success()
                    && String::from_utf8_lossy(&result.stdout).contains("1 passed"),
                "{result:?}"
            );
            return Ok(());
        }
        let request = Launch::resolve(vec![], None, None, None)?;
        let paths = Layout::Native.desktop()?;
        let mut work = Workspaces::new(paths.history)?;
        let dir = paths.workspace;
        fs::create_dir_all(&dir)?;
        let (first, web, _) = work.open(&dir, Router::new(), Router::new())?;
        let (second, _, _) = work.open(&dir, Router::new(), Router::new())?;
        for label in [&first, &second] {
            work.views.get_mut(label).unwrap().request =
                Some(WindowRequest::Launch(request.clone(), None));
        }
        let selection = || select(Layout::Native, "desktop", &dir);
        assert!(selection().is_err());
        work.exposure(&first, true)?;
        let initial = selection()?;
        let client = Connection::open(&initial)?;
        assert_ne!(client.base, web.origin);
        assert!(client.token != web.token);
        let refusal = reqwest::blocking::Client::new()
            .post(format!("{}{}", web.origin, crate::server::SAVE))
            .bearer_auth(&client.token)
            .header("origin", &web.origin)
            .send()?;
        assert_eq!(refusal.status(), 401);
        work.close(&first);
        assert!(Connection::open(&initial).is_ok());
        assert!(work.exposure(&first, false).is_err());
        work.exposure(&second, false)?;
        assert!(Connection::open(&initial).is_err());
        assert!(work.session(&second).is_some());
        work.exposure(&second, true)?;
        let next = selection()?;
        assert_ne!(next, initial);
        work.close(&second);
        assert!(Connection::open(&next).is_err());
        work.begin_shutdown().wait(|| panic!("shutdown timed out"))
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn other_desktop_attaches_only_with_consent() -> Result<()> {
        use sparkles_runtime::config::{
            layout::Layout,
            session::{Running, discover},
        };
        use std::{
            io::{BufRead, BufReader},
            process::{Command, Stdio},
        };
        let command = |role: &str, home: &Path| -> Result<Command> {
            let mut cmd = Command::new(std::env::current_exe()?);
            cmd.args([
                "--exact",
                "workspace::tests::other_desktop_attaches_only_with_consent",
                "--nocapture",
            ])
            .current_dir(home)
            .env("SPARKLES_ATTACHMENT_TEST", role)
            .env("XDG_CONFIG_HOME", home.join("config"))
            .env("XDG_DATA_HOME", home.join("data"))
            .env("SPARKLES_TOKEN", "ambient-sentinel")
            .env_remove("SPARKLES_CONFIG");
            Ok(cmd)
        };
        let run = |role: &str, home: &Path| -> Result<()> {
            let output = command(role, home)?.output()?;
            assert!(
                output.status.success()
                    && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
                "{output:?}"
            );
            Ok(())
        };
        let Ok(role) = std::env::var("SPARKLES_ATTACHMENT_TEST") else {
            return run("shared", tempfile::tempdir()?.path());
        };
        let paths = Layout::Native.desktop()?;
        let home = std::env::current_dir()?;
        if role == "owner" {
            fs::create_dir_all(&paths.workspace)?;
            let mut server = Server::open(paths.workspace, Router::new(), Router::new())?;
            server
                .state
                .upgrade()
                .unwrap()
                .get("main")
                .unwrap()
                .store
                .create_branch("review", &Default::default())?;
            run("private", &home)?;
            server.exposure(true, "desktop", Layout::Native)?;
            println!("owner ready");
            // The attachment process closes stdin to request shutdown.
            std::io::stdin().read_line(&mut String::new())?;
            server.exposure(false, "desktop", Layout::Native)?;
            run("revoked", &home)?;
            server.stop();
            return server.join();
        }
        let child = if role == "shared" {
            let mut child = command("owner", &home)?
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()?;
            let mut lines = BufReader::new(child.stdout.as_mut().unwrap()).lines();
            while !lines
                .next()
                .context("owner exited before sharing")??
                .ends_with("owner ready")
            {}
            Some(child)
        } else {
            None
        };
        let mut work = Workspaces::new(paths.history)?;
        let busy = work
            .open(&paths.workspace, Router::new(), Router::new())
            .err()
            .context("second writer opened")?;
        let Some(mut child) = child else {
            assert!(discover(&busy).is_none());
            return Ok(());
        };
        let Some(Running::Desktop(owner)) = discover(&busy) else {
            anyhow::bail!("shared Desktop was not discovered: {busy:#}");
        };
        let (label, session, grant) =
            work.open_shared(owner, Some("main".into()), Router::new(), Router::new())?;
        assert!(session.remote);
        assert!(!work.path(&label).unwrap().is_absolute());
        let http = reqwest::blocking::Client::builder().no_proxy().build()?;
        let request = |method, path: &str| {
            http.request(method, format!("{}{path}", session.origin))
                .bearer_auth(&session.token)
                .header("origin", &session.origin)
                .header("x-sparkles-window", &label)
                .header("x-sparkles-capability", &grant.capability)
                .header("x-sparkles-generation", grant.generation)
        };
        use axum::http::Method;
        for route in [crate::server::PREVIEW, crate::server::COMMIT] {
            assert_eq!(request(Method::POST, route).send()?.status(), 403);
        }
        let me = request(Method::GET, "/api/v1/auth/me")
            .send()?
            .error_for_status()?;
        let who: serde_json::Value = serde_json::from_slice(&me.bytes()?)?;
        assert_eq!(who["datasets"]["main"], "write");
        assert_eq!(who["server"], serde_json::json!([]));
        let health = request(Method::GET, "/api/v1/server/live")
            .send()?
            .error_for_status()?;
        assert!(!health.text()?.is_empty());
        let branches = "/api/v1/datasets/main/branches";
        let create = request(Method::POST, branches)
            .header("content-type", "application/json")
            .body(r#"{"name":"forbidden"}"#)
            .send()?;
        assert_eq!(create.status(), 403);
        // The workbench verifies the destination and head before each write.
        let revision = || -> Result<(String, u64)> {
            let response = request(Method::GET, branches).send()?.error_for_status()?;
            let list: serde_json::Value = serde_json::from_slice(&response.bytes()?)?;
            assert_eq!(list["dataset"], "main");
            assert_eq!(list["uploadBranchIfMatch"], true);
            let main = list["branches"]
                .as_array()
                .context("missing branches")?
                .iter()
                .find(|row| row["name"] == "main")
                .context("missing main branch")?;
            assert_eq!(main["id"], list["datasetId"]);
            let id = main["id"].as_str().context("missing branch id")?;
            let head = main["head"].as_u64().context("missing branch head")?;
            Ok((id.to_owned(), head))
        };
        let (dataset, initial) = revision()?;
        let upload = request(Method::POST, "/main/upload?receipt=true")
            .header("if-match", format!("W/\"{dataset}:{initial}:ttl\""))
            .header("accept", "application/json")
            .header("content-type", "multipart/form-data; boundary=part")
            .body(concat!(
                "--part\r\nContent-Disposition: form-data; name=\"file\"; filename=\"data.nt\"\r\n",
                "Content-Type: application/n-triples\r\n\r\n<urn:file> <urn:p> <urn:o> .\r\n--part--\r\n"
            ))
            .send()?
            .error_for_status()?;
        let (id, head) = revision()?;
        assert_eq!(id, dataset);
        assert_eq!(head, initial + 1);
        assert_eq!(upload.headers()["sparkles-dataset-id"], dataset);
        assert_eq!(upload.headers()["sparkles-commit"], head.to_string());
        let receipt: serde_json::Value = serde_json::from_slice(&upload.bytes()?)?;
        assert_eq!(receipt["committed"], true);
        assert_eq!(receipt["commit"]["seq"], head);
        let patch = request(
            Method::POST,
            &format!("/main/patch?receipt=true&expect=urn%3Auuid%3A{dataset}%23commit%3A{head}"),
        )
        .header("accept", "application/json")
        .header("content-type", "application/rdf-patch")
        .header("if-match", format!("W/\"{dataset}:{head}:ttl\""))
        .body("A <urn:patch> <urn:p> <urn:o> .\n")
        .send()?
        .error_for_status()?;
        assert_eq!(patch.headers()["sparkles-dataset-id"], dataset);
        assert_eq!(patch.headers()["sparkles-commit"], (head + 1).to_string());
        let receipt: serde_json::Value = serde_json::from_slice(&patch.bytes()?)?;
        assert_eq!(receipt["committed"], true);
        assert_eq!(receipt["commit"]["parent"], head);
        for (path, expected) in [("/main/sparql", true), ("/main@review/sparql", false)] {
            let answer = request(Method::POST, path)
                .header("content-type", "application/sparql-query")
                .header("accept", "application/sparql-results+json")
                .body("ASK { <urn:file> <urn:p> <urn:o> . <urn:patch> <urn:p> <urn:o> }")
                .send()?
                .error_for_status()?;
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&answer.bytes()?)?["boolean"],
                expected
            );
        }
        for path in [
            crate::server::SAVE,
            crate::server::EXPOSURE,
            "/_desktop/v1/reset/commit",
            "/_desktop/v1/wipe",
            "/api/v1/server/settings",
            "/api/v1/server/backups/policies",
            "/api/v1/datasets/main/settings",
        ] {
            let status = request(Method::POST, path).send()?.status();
            assert!(
                matches!(status.as_u16(), 403 | 404),
                "{path} returned {status}"
            );
        }
        assert!(
            work.open(&paths.workspace, Router::new(), Router::new())
                .is_err()
        );
        // New Window uses the stored generation and never gets a catalog
        // launch to replay, even after the independent owner releases its lock.
        let duplicate = |work: &mut Workspaces| {
            let view = &work.views[&label];
            assert!(view.launch().is_none());
            let Some(WindowRequest::Shared { owner, dataset }) = view.request.clone() else {
                panic!("missing shared window request")
            };
            assert_eq!(dataset.as_deref(), Some("main"));
            work.open_shared(owner, dataset, Router::new(), Router::new())
        };
        let (_, second, _) = duplicate(&mut work)?;
        assert!(second.remote);
        assert_ne!(session.origin, second.origin);
        assert!(child.wait()?.success());
        assert!(duplicate(&mut work).is_err());
        let mut replacement = Server::open(paths.workspace, Router::new(), Router::new())?;
        replacement.exposure(true, "desktop", Layout::Native)?;
        assert!(duplicate(&mut work).is_err());
        replacement.stop();
        replacement.join()?;
        work.begin_shutdown().wait(|| panic!("shutdown timed out"))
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
        let (label, old, _) = work.open(root.path(), Router::new(), bridge)?;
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
        let (_, new, _) = work.open(root.path(), Router::new(), Router::new())?;
        assert_ne!(old.token, new.token);
        assert!(work.draining.is_empty());
        work.begin_shutdown()
            .wait(|| panic!("unexpected shutdown timeout"))
    }

    fn hold_maintenance(server: &Server) -> Result<std::sync::mpsc::Sender<()>> {
        use std::sync::mpsc;
        let (start, started) = mpsc::channel();
        let (release, resume) = mpsc::channel();
        let state = server.state.upgrade().unwrap();
        state.start_task("maintenance", "main", move |_| {
            start.send(()).unwrap();
            let _ = resume.recv_timeout(SHUTDOWN_WAIT * 2);
            Ok(String::new())
        });
        started.recv_timeout(SHUTDOWN_WAIT)?;
        Ok(release)
    }

    /// An ingestion waits up to a day for the confirmation of its estimate, and for minutes
    /// for a model provider that does not answer. Closing the last window and quitting both
    /// end it.
    #[test]
    fn a_waiting_ingestion_holds_up_neither_close_nor_quit() -> Result<()> {
        use crate::embedded::tests::{pending_ingestion, stalled_ingestion};
        use sparkles_assist::ingest::Status;
        for (quit, stalled) in [(false, false), (true, false), (false, true), (true, true)] {
            let root = tempfile::tempdir()?;
            let path = root.path().canonicalize()?;
            let mut work = Workspaces::new(path.join("recent.json"))?;
            let (label, _, _) = work.open(&path, Router::new(), Router::new())?;
            let server = &work.servers[&path];
            let (task, _connection) = if stalled {
                let (task, connection) = stalled_ingestion(server)?;
                (task, Some(connection))
            } else {
                (pending_ingestion(server)?, None)
            };
            if quit {
                work.begin_shutdown()
                    .wait(|| panic!("the ingestion holds up the quit"))?;
            } else {
                work.close(&label);
                work.reap(SHUTDOWN_WAIT)?;
                assert!(work.draining.is_empty(), "the ingestion holds the catalog");
                work.open(&path, Router::new(), Router::new())?;
                work.begin_shutdown()
                    .wait(|| panic!("unexpected shutdown timeout"))?;
            }
            assert_eq!(task.state.lock().status, Status::Cancelled);
        }
        Ok(())
    }

    #[test]
    fn overdue_maintenance_keeps_the_workspace_draining_until_catalog_release() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().canonicalize()?;
        let mut work = Workspaces::new(path.join("recent.json"))?;
        let (label, _, _) = work.open(&path, Router::new(), Router::new())?;
        let release = hold_maintenance(&work.servers[&path])?;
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
        work.begin_shutdown()
            .wait(|| panic!("unexpected shutdown timeout"))
    }

    #[test]
    fn exit_without_a_quit_request_drains_an_overdue_worker() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().canonicalize()?;
        let mut work = Workspaces::new(path.join("recent.json"))?;
        work.open(&path, Router::new(), Router::new())?;
        let server = &work.servers[&path];
        let release = hold_maintenance(server)?;
        let lock = server
            .state
            .upgrade()
            .unwrap()
            .catalog
            .release_notification();
        let work = Mutex::new(work);
        std::thread::scope(|scope| -> Result<()> {
            let exit = scope.spawn(|| crate::drain_on_exit(&work));
            assert_eq!(
                lock.recv_timeout(SHUTDOWN_WAIT + Duration::from_millis(100)),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            );
            assert!(!exit.is_finished());
            release.send(())?;
            let error = exit.join().unwrap().unwrap_err().to_string();
            assert!(error.contains("shutdown deadline elapsed"), "{error}");
            assert_eq!(
                lock.try_recv(),
                Err(std::sync::mpsc::TryRecvError::Disconnected)
            );
            crate::drain_on_exit(&work)
        })
    }

    #[test]
    fn quit_waits_past_the_application_deadline_for_every_catalog() -> Result<()> {
        use crate::closing::{Decision, Guard};
        use std::sync::mpsc;

        let root = tempfile::tempdir()?;
        let mut work = Workspaces::new(root.path().join("recent.json"))?;
        let mut releases = Vec::new();
        let mut locks = Vec::new();
        for name in ["already-closing", "still-open"] {
            let path = root.path().join(name);
            fs::create_dir(&path)?;
            let (label, _, _) = work.open(&path, Router::new(), Router::new())?;
            let server = &work.servers[&path.canonicalize()?];
            releases.push(hold_maintenance(server)?);
            locks.push(
                server
                    .state
                    .upgrade()
                    .unwrap()
                    .catalog
                    .release_notification(),
            );
            if name == "already-closing" {
                work.close(&label);
            }
        }

        let guard = Guard::default();
        assert_eq!(guard.begin(), Decision::Later);
        let shutdown = work.begin_shutdown();
        let work = Mutex::new(work);
        let (notify, overdue) = mpsc::channel();
        let (reply, answer) = mpsc::channel();
        let (exited, exit_result) = mpsc::channel();
        let start = Instant::now();
        std::thread::scope(|scope| -> Result<()> {
            let quit = scope.spawn(|| {
                guard.resolve_quit(
                    Some(shutdown),
                    || notify.send(()).unwrap(),
                    || panic!("a failed drain must not run the installer"),
                    |result| reply.send(result.is_some()).unwrap(),
                )
            });
            overdue.recv_timeout(SHUTDOWN_WAIT * 2)?;
            assert!(start.elapsed() >= SHUTDOWN_WAIT);
            assert!(!guard.approved());
            assert!(
                work.lock()
                    .unwrap()
                    .open(root.path(), Router::new(), Router::new())
                    .is_err()
            );
            // Exit must join the worker even though the registry is empty.
            scope.spawn(|| exited.send(crate::drain_on_exit(&work)).unwrap());
            assert!(matches!(
                exit_result.recv_timeout(Duration::from_millis(100)),
                Err(mpsc::RecvTimeoutError::Timeout)
            ));
            for lock in &locks {
                assert_eq!(lock.try_recv(), Err(mpsc::TryRecvError::Empty));
            }

            // Even after the first overdue worker reports its timeout the
            // second catalog must still hold up process exit.
            releases[0].send(())?;
            assert_eq!(
                locks[0].recv_timeout(SHUTDOWN_WAIT),
                Err(mpsc::RecvTimeoutError::Disconnected)
            );
            assert!(!guard.approved());
            assert_eq!(answer.try_recv(), Err(mpsc::TryRecvError::Empty));
            releases[1].send(())?;
            let error = quit.join().unwrap().unwrap_err().to_string();
            assert_eq!(
                error.matches("shutdown deadline elapsed").count(),
                2,
                "{error}"
            );
            assert_eq!(locks[1].try_recv(), Err(mpsc::TryRecvError::Disconnected));
            assert!(guard.approved());
            assert!(answer.recv_timeout(SHUTDOWN_WAIT)?);
            assert_eq!(guard.begin(), Decision::Now);
            exit_result.recv_timeout(SHUTDOWN_WAIT)??;
            Ok(())
        })
    }
}

//! The WebView can request an action and return an opaque ticket. It
//! supplies neither a filesystem target nor proof of native confirmation.
pub(crate) mod config;
use crate::{closing, report, server, workspace::Workspaces, workspaces};
use anyhow::{Context, Result, bail, ensure};
use axum::{
    Extension, Json, Router,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
};
use serde::{Deserialize, Serialize};
use sparkles_client::credentials::private;
use sparkles_runtime::config::{
    Documents, deployment,
    instances::{Instance, valid_name},
    launch::{
        Launch, Target,
        recovery::{self, Identity, Inventory},
    },
    layout::Layout,
};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::mpsc,
    time::{Duration, Instant},
};
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons};

fn valid(name: &str) -> bool {
    name == "desktop" || valid_name(name)
}

#[derive(Serialize, Deserialize, PartialEq, Debug)]
#[serde(deny_unknown_fields)]
struct Owner {
    version: u32,
    id: Identity,
    layout: Layout,
    name: String,
}

// Resolve existing ancestors too, so an alias followed by a missing child
// cannot hide a configured storage root inside the workspace.
fn physical(path: &Path) -> Result<PathBuf> {
    let absolute = std::path::absolute(path)?;
    for ancestor in absolute.ancestors() {
        match ancestor.canonicalize() {
            Ok(mut resolved) => {
                for part in absolute.strip_prefix(ancestor)?.components() {
                    match part {
                        std::path::Component::ParentDir => {
                            resolved.pop();
                        }
                        std::path::Component::Normal(name) => resolved.push(name),
                        _ => (),
                    }
                }
                return Ok(resolved);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && !ancestor.is_symlink() => (),
            Err(e) => return Err(e.into()),
        }
    }
    bail!("cannot resolve storage path")
}

fn separate(path: &Path, other: &Path) -> Result<()> {
    let path = physical(path)?;
    let other = physical(other)?;
    for (root, child) in [(&path, &other), (&other, &path)] {
        ensure!(!child.starts_with(root), "overlapping workspace");
        if root.try_exists()? {
            let id = recovery::input_identity(root)?;
            for ancestor in child.ancestors() {
                if ancestor.try_exists()? {
                    ensure!(
                        recovery::input_identity(ancestor)? != id,
                        "aliased workspace"
                    );
                }
            }
        }
    }
    Ok(())
}

fn managed(req: &Launch) -> Result<(PathBuf, Layout)> {
    let name = &req.selected.name;
    let Target::Catalog(path) = &req.selected.target else {
        bail!("not embedded")
    };
    ensure!(
        valid(name) && path.is_absolute() && path.parent().is_some(),
        "invalid managed workspace"
    );
    let mut docs = Documents::read(&req.config)?;
    let (deployment, _) = deployment::decode(&mut docs, false)?;
    let (storage, policy) = deployment.recovery_paths(&docs)?;
    for other in storage.iter().chain(&policy) {
        separate(path, other)?;
    }
    let layout = if name == "desktop" {
        req.layout
    } else {
        let entry = deployment
            .instances
            .get(name)
            .context("unmanaged directory")?;
        ensure!(
            req.choices.get(name).is_some_and(
                |choice| choice.target == req.selected.target && choice.alternative.is_some()
            ),
            "unmanaged selection"
        );
        ensure!(
            matches!(entry, Instance::Embedded { data_dir: None, .. }),
            "registered directory"
        );
        entry.layout(req.layout)
    };
    let expected = if name == "desktop" {
        layout.desktop()?.workspace
    } else {
        layout.workspace(name)?
    };
    ensure!(*path == expected, "unmanaged directory");
    for (other, entry) in deployment.instances {
        if other != *name && matches!(entry, Instance::Embedded { .. }) {
            separate(path, &entry.catalog(&other, req.layout)?)?;
        }
    }
    for file in docs.files {
        separate(path, &file)?;
    }
    for layout in [Layout::Native, Layout::Xdg] {
        for root in [layout.config()?, layout.data()?] {
            ensure!(!root.starts_with(path), "protected application root");
        }
    }
    if let Some(home) = std::env::home_dir() {
        ensure!(!home.starts_with(path), "protected home");
    }
    Ok((path.clone(), layout))
}

// Check the application root itself and every component below it. Platform
// directories above it may be aliases, such as /var on macOS.
fn unlinked(root: &Path, path: &Path) -> Result<bool> {
    for component in path.ancestors() {
        let meta = fs::symlink_metadata(component)?;
        if meta.is_symlink() {
            return Ok(false);
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if meta.file_attributes() & 0x400 != 0 {
                return Ok(false);
            }
        }
        if component == root {
            return Ok(true);
        }
    }
    Ok(false)
}

fn owner(path: &Path, layout: Layout, name: &str) -> Result<Owner> {
    // Layout places the default workspace at data/workspace and named
    // workspaces at data/workspaces/<name>.
    let parent = path.parent().context("filesystem root")?;
    let data = if name == "desktop" {
        parent
    } else {
        parent.parent().context("missing data root")?
    };
    ensure!(
        unlinked(data, path)? && !fs::metadata(path)?.permissions().readonly(),
        "linked or read-only workspace"
    );
    recovery::same_mount(parent, path)?;
    Ok(Owner {
        version: 1,
        id: recovery::identity(path)?,
        layout,
        name: name.into(),
    })
}

fn initialize(path: &Path, layout: Layout, name: &str) -> Result<()> {
    // create_dir is the ownership decision. Even an empty pre-existing
    // directory may belong to an earlier release or another application.
    fs::create_dir_all(path.parent().context("filesystem root")?)?;
    match private::create_directory(path) {
        Ok(()) => {
            let record = owner(path, layout, name)?;
            ensure!(
                fs::read_dir(path)?.next().is_none(),
                "workspace no longer empty"
            );
            private::replace(&path.join(recovery::OWNER), &serde_json::to_vec(&record)?)?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
        Err(e) => return Err(e.into()),
    }
    Ok(())
}

fn verify(path: &Path, layout: Layout, name: &str) -> Result<()> {
    let current = owner(path, layout, name)?;
    let bytes = private::read(&path.join(recovery::OWNER))?.context("unmarked workspace")?;
    let record: Owner = serde_json::from_slice(&bytes)?;
    ensure!(
        record == current,
        "unsupported or mismatched workspace owner"
    );
    Ok(())
}

pub fn prepare(req: &Launch) -> Result<()> {
    let Target::Catalog(path) = &req.selected.target else {
        return Ok(());
    };
    if let Ok((path, layout)) = managed(req) {
        config::recover(&layout.config()?)?;
        initialize(&path, layout, &req.selected.name)?;
        if path.join(recovery::JOURNAL).try_exists()? {
            verify(&path, layout, &req.selected.name)?;
            recovery::recover(&path)
                .with_context(|| format!("Recovery pending at {}", path.display()))?;
        }
    } else {
        fs::create_dir_all(path)?;
    }
    Ok(())
}

#[derive(Clone, Copy, Deserialize, PartialEq, Debug)]
#[serde(rename_all = "lowercase")]
enum Action {
    Config,
    Wipe,
}
impl Action {
    fn label(self) -> &'static str {
        match self {
            Self::Config => "Reset Config",
            Self::Wipe => "Wipe Data",
        }
    }
    fn phrase(self, name: &str) -> String {
        format!("{} {name}", self.label().to_uppercase())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Preview {
    action: Action,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Commit {
    id: String,
}

type WindowSelections = Vec<(String, u64)>;

#[derive(PartialEq)]
struct Snapshot {
    path: PathBuf,
    layout: Layout,
    windows: WindowSelections,
    inventory: Inventory,
    settings: Option<config::Config>,
}
pub struct Plan {
    id: String,
    expires: Instant,
    action: Action,
    generation: u64,
    snapshot: Snapshot,
}

fn active(work: &Workspaces, label: &str) -> Result<(Launch, PathBuf, WindowSelections)> {
    ensure!(!work.frozen, "busy");
    let req = work
        .views
        .get(label)
        .and_then(|v| v.launch())
        .context("no embedded view")?;
    let path = work.path(label).context("closed")?;
    ensure!(
        path.is_absolute()
            && matches!(&req.selected.target,Target::Catalog(p) if p.canonicalize().ok().as_deref()==Some(path)),
        "not embedded"
    );
    work.check_local(path)?;
    let mut windows = vec![];
    for (id, v) in &work.views {
        if work.path(id) == Some(path) {
            windows.push((id.clone(), v.selection));
        } else if let Some(other) = work.path(id).filter(|p| p.is_absolute()) {
            separate(path, other)?;
        }
    }
    windows.sort();
    Ok((req.clone(), path.into(), windows))
}

// The change writer normally batches commits. Ensure the preview sees
// completed writes even when opened immediately after an import. Take no
// workspace registry guard into filesystem I/O.
fn flushed_inventory(
    state: std::sync::Arc<sparkles_runtime::state::AppState>,
) -> Result<Inventory> {
    recovery::inspect_live(&state.data_dir, &state.catalog)
}

fn snapshot(
    app: &AppHandle,
    window: &server::Window,
    action: Action,
) -> Result<(Launch, Snapshot)> {
    let (req, path, windows) = active(&workspaces(app), &window.label)?;
    let (expected, layout) = managed(&req)?;
    ensure!(path == expected.canonicalize()?, "workspace changed");
    verify(&expected, layout, &req.selected.name)?;
    let state = workspaces(app).check_local(&path)?;
    let inventory = flushed_inventory(state)?;
    let settings = if action == Action::Config {
        Some(config::Config::inspect(
            layout.config()?,
            &req.selected.name,
            &req.config,
        )?)
    } else {
        None
    };
    Ok((
        req,
        Snapshot {
            path,
            layout,
            windows,
            inventory,
            settings,
        },
    ))
}

pub fn eligible(app: &AppHandle, window: &server::Window) -> bool {
    let check = || -> Result<bool> {
        let (req, path, _) = active(&workspaces(app), &window.label)?;
        let (expected, layout) = managed(&req)?;
        verify(&expected, layout, &req.selected.name)?;
        let state = workspaces(app).check_local(&path)?;
        Ok(path == expected.canonicalize()? && recovery::eligible(&path, &state.catalog))
    };
    check().unwrap_or(false) && window.while_current(|| ()).is_some()
}

impl Plan {
    fn check(&self, id: &str, generation: u64) -> Result<()> {
        ensure!(
            self.id == id && self.generation == generation,
            "stale preview"
        );
        self.check_expiry(Instant::now())
    }

    fn check_expiry(&self, now: Instant) -> Result<()> {
        ensure!(now < self.expires, "stale preview");
        Ok(())
    }

    fn ready(&self, req: &Launch, mut now: impl FnMut() -> Instant) -> Result<()> {
        self.check_expiry(now())?;
        let (expected, layout) = managed(req)?;
        ensure!(
            expected.canonicalize()? == self.snapshot.path && layout == self.snapshot.layout,
            "workspace changed"
        );
        verify(&expected, layout, &req.selected.name)?;
        // Deployment and ownership checks can outlast the preview. This is the
        // last callback before wipe publishes its first manifest.
        self.check_expiry(now())
    }

    fn message(&self, req: &Launch) -> String {
        let s = &self.snapshot;
        let changes = if let Some(config) = &s.settings {
            format!(
                "Clear Desktop preferences and history. No dataset backup is needed. Keep catalogs, logins, policies, includes, shared definitions and other layouts. Choose a local workspace once.\n{}\nNext launch reads {}",
                config.describe(),
                if req.config.is_empty() {
                    "the default config locations".into()
                } else {
                    req.config
                        .iter()
                        .map(|p| p.display().to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                }
            )
        } else {
            format!(
                "Delete datasets, indexes and history under {} and replace {} with a fresh main. Recovery requires a backup. Configuration, external stores, source files, credentials and backups remain. This does not securely erase storage.",
                s.path.join("databases").display(),
                s.path.join("config.json").display()
            )
        };
        format!(
            "{} — {}\n{}\n\n{}\n\nDatasets: {}\nWindows: {}",
            self.action.label(),
            req.selected.name,
            s.path.display(),
            changes,
            s.inventory.names().collect::<Vec<_>>().join(", "),
            s.windows
                .iter()
                .map(|(id, _)| id.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )
    }
}

fn consent(
    continued: bool,
    phrase: &str,
    prompt: impl FnOnce() -> Result<Option<String>>,
) -> Result<bool> {
    Ok(continued && prompt()?.as_deref() == Some(phrase))
}

// No listener or application content in the confirmation window. Its
// navigation hook consumes button signals locally and denies all navigation.
fn confirm(app: &AppHandle, parent: &WebviewWindow, plan: &Plan, name: &str) -> Result<bool> {
    let label = plan.action.label();
    let continued = app
        .dialog()
        .message(plan.message(&crate::launch::request(app, parent.label()).context("closed")?))
        .parent(parent)
        .title(label)
        .buttons(MessageDialogButtons::OkCancelCustom(
            "Continue".into(),
            "Cancel".into(),
        ))
        .blocking_show();
    let phrase = plan.action.phrase(name);
    consent(continued, &phrase, || {
        let script = include_str!("reset/confirm.js")
            .replace("__PHRASE__", &serde_json::to_string(&phrase)?)
            .replace("__ACTION__", &serde_json::to_string(label)?);
        let (send, recv) = mpsc::channel();
        let cancel = send.clone();
        let dialog = WebviewWindowBuilder::new(
            app,
            "reset-confirm",
            WebviewUrl::External("about:blank".parse()?),
        )
        .parent(parent)?
        .title(label)
        .inner_size(610., 220.)
        .resizable(false)
        .center()
        .initialization_script(script)
        .on_navigation(move |url| {
            if url.as_str() == "about:blank" {
                return true;
            }
            let _ = send.send(url.as_str() == "https://confirm.invalid/");
            false
        })
        .build()?;
        dialog.on_window_event(move |event| {
            if matches!(
                event,
                tauri::WindowEvent::Destroyed | tauri::WindowEvent::CloseRequested { .. }
            ) {
                let _ = cancel.send(false);
            }
        });
        let ok = recv
            .recv_timeout(plan.expires.saturating_duration_since(Instant::now()))
            .unwrap_or(false);
        let typed = if ok {
            let (tx, rx) = mpsc::channel();
            dialog.eval_with_callback("document.querySelector('input').value", move |s| {
                let _ = tx.send(s);
            })?;
            rx.recv_timeout(Duration::from_secs(2))
                .ok()
                .and_then(|s| serde_json::from_str::<String>(&s).ok())
        } else {
            None
        };
        let _ = dialog.destroy();
        Ok(typed)
    })
}

fn preview(
    app: &AppHandle,
    window: server::Window,
    action: Action,
) -> Result<Response, StatusCode> {
    if let Some(view) = workspaces(app).views.get_mut(&window.label) {
        view.plan = None;
    }
    window.while_current(|| ()).ok_or(StatusCode::CONFLICT)?;
    let (req, snapshot) = snapshot(app, &window, action).map_err(|_| StatusCode::FORBIDDEN)?;
    let parent = app
        .get_webview_window(&window.label)
        .ok_or(StatusCode::CONFLICT)?;
    let plan = Plan {
        id: server::secret().map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?,
        generation: window.generation,
        action,
        snapshot,
        expires: Instant::now() + Duration::from_secs(60),
    };
    let confirmed =
        confirm(app, &parent, &plan, &req.selected.name).map_err(|_| StatusCode::CONFLICT)?;
    complete_preview(&mut workspaces(app), &window, plan, confirmed)
}

fn complete_preview(
    work: &mut Workspaces,
    window: &server::Window,
    plan: Plan,
    confirmed: bool,
) -> Result<Response, StatusCode> {
    plan.check(&plan.id, window.generation)
        .map_err(|_| StatusCode::CONFLICT)?;
    if !confirmed {
        return Ok(StatusCode::NO_CONTENT.into_response());
    }
    let id = plan.id.clone();
    if active(work, &window.label)
        .map_err(|_| StatusCode::CONFLICT)?
        .2
        != plan.snapshot.windows
    {
        return Err(StatusCode::CONFLICT);
    }
    let view = work
        .views
        .get_mut(&window.label)
        .ok_or(StatusCode::CONFLICT)?;
    window
        .while_current(|| view.plan = Some(plan))
        .ok_or(StatusCode::CONFLICT)?;
    Ok((
        [("cache-control", "no-store")],
        Json(serde_json::json!({"id":id})),
    )
        .into_response())
}

// Consume the ticket before any revalidation. A failed attempt requires
// a new native confirmation, even when the caller supplied an invalid ID.
fn consume(
    work: &mut Workspaces,
    window: &server::Window,
    input: &Commit,
) -> Result<Plan, StatusCode> {
    let plan = work
        .views
        .get_mut(&window.label)
        .and_then(|v| v.plan.take())
        .ok_or(StatusCode::CONFLICT)?;
    plan.check(&input.id, window.generation)
        .map_err(|_| StatusCode::CONFLICT)?;
    window.while_current(|| plan).ok_or(StatusCode::CONFLICT)
}

fn commit(
    app: &AppHandle,
    window: server::Window,
    input: Commit,
) -> Result<StatusCode, StatusCode> {
    let ticket = consume(&mut workspaces(app), &window, &input);
    let plan = ticket.map_err(|status| {
        if eligible(app, &window) {
            status
        } else {
            StatusCode::FORBIDDEN
        }
    })?;
    let (req, current) = snapshot(app, &window, plan.action).map_err(|_| StatusCode::CONFLICT)?;
    if current != plan.snapshot {
        return Err(StatusCode::CONFLICT);
    }
    let guard = app.state::<closing::Guard>();
    if guard.begin() != closing::Decision::Later {
        return Err(StatusCode::CONFLICT);
    }
    let windows = current
        .windows
        .iter()
        .map(|(label, _)| app.get_webview_window(label))
        .collect::<Option<Vec<_>>>();
    let Some(windows) = windows else {
        guard.release();
        return Err(StatusCode::CONFLICT);
    };

    let ready = || -> Result<server::Server> {
        for view in &windows {
            view.set_enabled(false)?;
        }
        ensure!(closing::allow_recovery(&windows), "unsaved changes");
        let mut work = workspaces(app);
        ensure!(
            active(&work, &window.label)?.2 == current.windows,
            "windows changed"
        );
        plan.check(&input.id, window.generation)?;
        window.while_current(|| ()).context("expired")?;
        work.freeze(&current.path)
    };
    let Ok(server) = ready() else {
        for view in windows {
            let _ = view.set_enabled(true);
        }
        guard.release();
        return Err(StatusCode::CONFLICT);
    };
    let app = app.clone();
    // The POST must return before waiting for this very listener to drain.
    tauri::async_runtime::spawn_blocking(move || {
        let guard = RecoveryGuard(&app);
        let result = execute(&app, server, req.clone(), plan, &windows);
        drop(guard);
        if let Err(error) = result {
            // The old listener and its grants have been revoked. Only a
            // fresh native launch can recover the journal and issue a grant.
            let reopen = app.dialog().message(format!(
                "Workspace closed at {}.\n\n{error:#}\n\nReopen to resume pending recovery. If the workspace is busy, wait for it to close and try again from File.",
                current.path.display()
            )).title("Desktop recovery")
              .buttons(MessageDialogButtons::OkCancelCustom("Reopen workspace".into(), "Close".into()))
              .blocking_show();
            if reopen {
                report(&app, crate::open_request(&app, req));
            }
            for view in windows {
                let _ = view.destroy();
            }
        }
    });
    Ok(StatusCode::ACCEPTED)
}

struct RecoveryGuard<'a>(&'a AppHandle);
impl Drop for RecoveryGuard<'_> {
    fn drop(&mut self) {
        workspaces(self.0).frozen = false;
        self.0.state::<closing::Guard>().release();
    }
}

fn drain(
    mut server: server::Server,
    timeout: Duration,
    retain: impl FnOnce(server::Server),
) -> Result<()> {
    server.stop();
    match server.completion(timeout) {
        Some(result) => result,
        None => {
            retain(server);
            bail!("Workspace shutdown exceeded the deadline. Start a new preview.")
        }
    }
}

fn execute(
    app: &AppHandle,
    server: server::Server,
    mut req: Launch,
    plan: Plan,
    windows: &[WebviewWindow],
) -> Result<()> {
    drain(server, server::SHUTDOWN_WAIT, |pending| {
        workspaces(app).retain_draining(plan.snapshot.path.clone(), pending)
    })?;
    let snapshot = &plan.snapshot;
    let path = &snapshot.path;
    let name = &req.selected.name;
    let ready = || plan.ready(&req, Instant::now);
    if let Some(settings) = &snapshot.settings {
        let config_dir = snapshot.layout.config()?;
        recovery::offline(path, &snapshot.inventory, || {
            ready()?;
            settings.apply(name, &req.config, plan.expires)
        })
        .with_context(|| format!("Check Desktop settings at {}", config_dir.display()))?;
        workspaces(app).clear_history(&snapshot.layout.desktop()?.history);
        for window in windows {
            window.eval("for (const key of ['sparkles.theme','sparkles.lint','sparkles.querySettings','sparkles.dataset']) localStorage.removeItem(key)")?;
        }
    } else {
        recovery::wipe(path, &snapshot.inventory, ready)?;
        req.selected.dataset = Some("main".into());
    }
    workspaces(app).frozen = false;
    if plan.action == Action::Config {
        let choice = app
            .dialog()
            .message(format!(
                "Open {} with default preferences or choose another local workspace?",
                path.display()
            ))
            .title("Choose a local workspace")
            .buttons(MessageDialogButtons::OkCancelCustom(
                "Open workspace".into(),
                "Choose folder…".into(),
            ))
            .blocking_show();
        req.selected.dataset = None;
        if !choice && let Some(folder) = app.dialog().file().blocking_pick_folder() {
            req = crate::folder_request(&folder.into_path()?)?;
        }
        crate::open_request_with_history(app, req, Some(snapshot.layout))?;
    } else {
        crate::open_request(app, req)?;
    }
    for window in windows {
        window.destroy()?;
    }
    Ok(())
}

pub fn routes(app: AppHandle, router: Router) -> Router {
    let read = app.clone();
    let preview_route = move |Extension(window): Extension<server::Window>,
                              Json(input): Json<Preview>| async move {
        tauri::async_runtime::spawn_blocking(move || preview(&read, window, input.action))
            .await
            .unwrap_or(Err(StatusCode::INTERNAL_SERVER_ERROR))
    };
    let commit_route = move |Extension(window): Extension<server::Window>,
                             Json(input): Json<Commit>| async move {
        tauri::async_runtime::spawn_blocking(move || commit(&app, window, input))
            .await
            .unwrap_or(Err(StatusCode::INTERNAL_SERVER_ERROR))
    };
    router
        .route(server::PREVIEW, post(preview_route))
        .route(server::COMMIT, post(commit_route))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::server::Server;

    #[test]
    fn never_adopts_existing_directories_or_copied_markers() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let p = temp.path().join("workspace");
        let old = temp.path().join("old");
        private::directory(&old)?;
        initialize(&old, Layout::Native, "desktop")?;
        assert!(!old.join(recovery::OWNER).exists());
        initialize(&p, Layout::Native, "desktop")?;
        verify(&p, Layout::Native, "desktop")?;
        assert!(verify(&p, Layout::Xdg, "desktop").is_err());
        assert!(verify(&p, Layout::Native, "different").is_err());
        fs::copy(p.join(recovery::OWNER), old.join(recovery::OWNER))?;
        assert!(verify(&old, Layout::Native, "desktop").is_err());
        assert!(separate(&p, &p.join("overlap")).is_err());
        Ok(())
    }

    #[test]
    fn deployment_storage_in_an_include_excludes_managed_workspace() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("sparkles.json");
        let include = temp.path().join("shared/site.json");
        fs::create_dir(include.parent().unwrap())?;
        fs::write(&root, br#"{"version":1,"include":["shared/site.json"]}"#)?;
        let path = Layout::Native.desktop()?.workspace;
        for doc in [
            serde_json::json!({"version":1,"server":{"data":path}}),
            serde_json::json!({"version":1,"datasets":[{"name":"other","storage":{"persistent":path.join("databases/main")}}]}),
        ] {
            fs::write(&include, serde_json::to_vec(&doc)?)?;
            let req = Launch::resolve(vec![root.clone()], None, None, None)?;
            assert!(managed(&req).is_err());
        }
        Ok(())
    }

    // Keep changes to the working directory and home out of parallel tests.
    #[cfg(target_os = "linux")]
    pub(crate) fn in_test_home(test: &str) -> Result<bool> {
        if std::env::var("SPARKLES_RESET_HOME_TEST").as_deref() == Ok(test) {
            return Ok(true);
        }
        let home = tempfile::tempdir()?;
        let result = std::process::Command::new(std::env::current_exe()?)
            .args(["--exact", test, "--nocapture"])
            .current_dir(home.path())
            .env("SPARKLES_RESET_HOME_TEST", test)
            .env("HOME", home.path())
            .env("XDG_CONFIG_HOME", home.path().join("config"))
            .env("XDG_DATA_HOME", home.path().join("data"))
            .env_remove("SPARKLES_CONFIG")
            .output()?;
        assert!(
            result.status.success() && String::from_utf8_lossy(&result.stdout).contains("1 passed"),
            "{result:?}"
        );
        Ok(false)
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn deployment_protects_working_directory_storage_and_policy() -> Result<()> {
        if !in_test_home("reset::tests::deployment_protects_working_directory_storage_and_policy")?
        {
            return Ok(());
        }
        let cwd = std::env::current_dir()?;
        let file = cwd.join("deployment/site.json");
        fs::create_dir(file.parent().unwrap())?;
        let roots = std::slice::from_ref(&file);
        let paths = Layout::Native.desktop()?;
        let storage = paths.workspace.strip_prefix(&cwd)?;
        let history = paths.history.strip_prefix(&cwd)?;
        private::directory(paths.history.parent().unwrap())?;
        let sentinel = br#"{"version":1,"paths":["keep"]}"#;
        private::replace(&paths.history, sentinel)?;
        for doc in [
            serde_json::json!({"version":1,"server":{"data":storage}}),
            serde_json::json!({"version":1,"datasets":[{"name":"other","storage":{"persistent":storage.join("databases/main")}}]}),
        ] {
            fs::write(&file, serde_json::to_vec(&doc)?)?;
            let req = Launch::resolve(roots.to_vec(), None, None, None)?;
            assert_eq!(
                managed(&req).unwrap_err().to_string(),
                "overlapping workspace"
            );
        }
        for doc in [
            serde_json::json!({"version":1,"server":{"settings":history}}),
            serde_json::json!({"version":1,"auth":history}),
            serde_json::json!({"version":1,"datasets":[{"name":"other","storage":"memory","guard":{"file":history}}]}),
        ] {
            fs::write(&file, serde_json::to_vec(&doc)?)?;
            let err =
                config::Config::inspect(Layout::Native.config()?, "desktop", roots).unwrap_err();
            assert_eq!(
                err.to_string(),
                "Desktop state overlaps retained configuration"
            );
            assert_eq!(fs::read(&paths.history)?, sentinel);
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn wipe_expiring_during_final_validation_never_publishes() -> Result<()> {
        if !in_test_home("reset::tests::wipe_expiring_during_final_validation_never_publishes")? {
            return Ok(());
        }
        let req = Launch::resolve(vec![], None, None, None)?;
        let (path, layout) = managed(&req)?;
        prepare(&req)?;
        let mut server = Server::open(path.clone(), Router::new(), Router::new())?;
        server.stop();
        server.join()?;
        let plan = Plan {
            id: "once".into(),
            generation: 1,
            action: Action::Wipe,
            expires: Instant::now() + Duration::from_secs(60),
            snapshot: Snapshot {
                path: path.clone(),
                layout,
                inventory: recovery::inspect(&path)?,
                windows: vec![],
                settings: None,
            },
        };
        let mut clock = [plan.expires - Duration::from_millis(1), plan.expires].into_iter();
        let err = recovery::wipe(&path, &plan.snapshot.inventory, || {
            plan.ready(&req, || clock.next().unwrap())
        })
        .unwrap_err();
        assert_eq!(err.to_string(), "stale preview");
        assert!(clock.next().is_none());
        assert!(!path.join(recovery::JOURNAL).exists());
        assert_eq!(recovery::inspect(&path)?, plan.snapshot.inventory);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn history_follows_instance_overrides_in_both_directions() -> Result<()> {
        use crate::workspace::{View, WindowRequest, effective_layout};
        if !in_test_home("reset::tests::history_follows_instance_overrides_in_both_directions")? {
            return Ok(());
        }
        let file = std::env::home_dir().unwrap().join("site.json");
        for layout in [Layout::Native, Layout::Xdg] {
            let other = layout.other();
            let active = layout.desktop()?.history;
            let retained = other.desktop()?.history;
            for (path, sentinel) in [(&active, "active"), (&retained, "keep")] {
                private::directory(path.parent().unwrap())?;
                private::replace(
                    path,
                    &serde_json::to_vec(&serde_json::json!({"version":1,"paths":[sentinel]}))?,
                )?;
            }
            let before = fs::read(&retained)?;
            fs::write(
                &file,
                serde_json::to_vec(&serde_json::json!({
                "version":1, "storage":{"layout":other}, "instances":{
                    "desk":{"kind":"embedded","environment":"local","storage":{"layout":layout}}
                }}))?,
            )?;
            let req = Launch::resolve(vec![file.clone()], Some("desk".into()), None, None)?;
            assert_eq!(effective_layout(&req)?, layout);
            let (path, selected) = managed(&req)?;
            assert_eq!(selected, layout);
            let mut work = Workspaces::new(retained.clone())?;
            let mut original = View::new(other.workspace("original")?);
            original.request = Some(WindowRequest::Launch(
                Launch::resolve(vec![file.clone()], None, None, None)?,
                None,
            ));
            work.views.insert("other".into(), original);
            work.remember("other")?;
            let old = fs::read(&retained)?;
            assert_ne!(old, before);
            let mut view = View::new(path.clone());
            view.request = Some(WindowRequest::Launch(req.clone(), None));
            work.views.insert("active".into(), view);
            work.remember("active")?;
            assert_eq!(work.recent(), &[path, PathBuf::from("active")]);
            assert!(work.focus("other".into()));
            config::Config::inspect(layout.config()?, "desk", &req.config)?.apply(
                "desk",
                &req.config,
                Instant::now() + Duration::from_secs(60),
            )?;
            work.clear_history(&active);
            assert_eq!(fs::read(&retained)?, old);
            assert_eq!(work.recent().last(), Some(&PathBuf::from("keep")));
            assert!(work.focus("active".into()));
            assert!(work.recent().is_empty() && !active.exists());

            // Make the default launch select the other layout in both directions.
            let default = Layout::Native.config()?.join("sparkles.json");
            fs::copy(&file, &default)?;
            let folder = tempfile::tempdir()?;
            let chosen = crate::folder_request(folder.path())?;
            assert_eq!(effective_layout(&chosen)?, other);
            let (label, _, _) =
                work.open_target(chosen.selected.target.clone(), Router::new(), Router::new())?;
            work.views.get_mut(&label).unwrap().request =
                Some(WindowRequest::Launch(chosen, Some(selected)));
            work.remember(&label)?;
            assert_eq!(work.recent(), &[folder.path().canonicalize()?]);
            assert_eq!(fs::read(&retained)?, old);
            assert_eq!(Workspaces::new(active)?.recent(), work.recent());
            work.begin_shutdown()
                .wait(|| panic!("server failed to drain"))?;
        }
        Ok(())
    }

    #[test]
    fn explicit_remote_and_registered_selections_are_ineligible() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let config = temp.path().join("sparkles.json");
        fs::write(
            &config,
            serde_json::to_vec(
                &serde_json::json!({"version":1,"instances":{"desk":{"kind":"embedded","environment":"local","dataDir":Layout::Native.workspace("desk")?}}}),
            )?,
        )?;
        let mut req = Launch::resolve(vec![config], Some("desk".into()), None, None)?;
        assert!(managed(&req).is_err());
        req.selected.name = "desktop".into();
        for target in [
            Target::Remote("http://127.0.0.1:1234".into()),
            Target::Store(temp.path().into()),
            Target::Catalog(Layout::Native.config()?),
            Target::Catalog(Layout::Native.data()?),
            Target::Catalog(std::env::home_dir().unwrap()),
            Target::Catalog(temp.path().ancestors().last().unwrap().into()),
        ] {
            req.selected.target = target;
            assert!(managed(&req).is_err());
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn aliases_above_application_roots_allow_reset_but_managed_links_do_not() -> Result<()> {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir()?;
        let base = temp.path().join("private");
        let alias = temp.path().join("alias");
        fs::create_dir(&base)?;
        symlink(&base, &alias)?;

        let data = alias.join("data");
        let path = data.join("workspaces/desk");
        initialize(&path, Layout::Native, "desk")?;
        verify(&path, Layout::Native, "desk")?;
        verify(&path.canonicalize()?, Layout::Native, "desk")?;
        fs::rename(data.join("workspaces"), data.join("saved"))?;
        symlink("saved", data.join("workspaces"))?;
        assert!(verify(&path, Layout::Native, "desk").is_err());

        let config = alias.join("config");
        let prefs = config.join("instances/desk/preferences.json");
        private::directory(&config)?;
        private::directory(prefs.parent().unwrap())?;
        let bytes = br#"{"version":1,"theme":"dark"}"#;
        private::replace(&prefs, bytes)?;
        let plan = config::Config::inspect(config.clone(), "desk", &[])?;
        fs::rename(config.join("instances"), config.join("saved"))?;
        symlink("saved", config.join("instances"))?;
        let expires = Instant::now() + Duration::from_secs(60);
        assert!(plan.apply("desk", &[], expires).is_err());
        assert_eq!(fs::read(&prefs)?, bytes);
        fs::remove_file(config.join("instances"))?;
        fs::rename(config.join("saved"), config.join("instances"))?;
        plan.apply("desk", &[], expires)?;
        assert!(!prefs.exists());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_hard_links_and_unknown_contents_refuse_without_touching_sentinels() -> Result<()> {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir()?;
        let p = temp.path().join("workspace");
        initialize(&p, Layout::Native, "desktop")?;
        let mut server = Server::open(p.clone(), Router::new(), Router::new())?;
        server.stop();
        server.join()?;
        let link = temp.path().join("linked");
        symlink(&p, &link)?;
        assert!(verify(&link, Layout::Native, "desktop").is_err());
        let sentinel = temp.path().join("backup");
        fs::write(&sentinel, "keep")?;
        let candidate = p.join("databases/main/prefixes.json");
        symlink(&sentinel, &candidate)?;
        assert!(recovery::inspect(&p).is_err());
        fs::remove_file(&candidate)?;
        fs::hard_link(&sentinel, &candidate)?;
        assert!(recovery::inspect(&p).is_err());
        fs::remove_file(&candidate)?;
        fs::write(p.join("notes"), "keep")?;
        assert!(recovery::inspect(&p).is_err());
        assert_eq!(fs::read_to_string(sentinel)?, "keep");
        #[cfg(target_os = "linux")]
        assert!(recovery::same_mount(&p, Path::new("/proc")).is_err());
        Ok(())
    }

    #[test]
    fn confirmation_is_exact_and_preview_accepts_no_paths() {
        assert_eq!(Action::Wipe.phrase("desktop"), "WIPE DATA desktop");
        assert_eq!(Action::Config.phrase("desk"), "RESET CONFIG desk");
        assert!(serde_json::from_str::<Preview>(r#"{"action":"wipe","path":"/"}"#).is_err());
        assert!(serde_json::from_str::<Commit>(r#"{"id":"a","confirmed":true}"#).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn reset_preserves_triples_and_revokes_all_windows() -> Result<()> {
        use crate::workspace::WindowRequest;
        use sparkles_runtime::config::session::{Connection, select};
        if !in_test_home("reset::tests::reset_preserves_triples_and_revokes_all_windows")? {
            return Ok(());
        }
        let req = Launch::resolve(vec![], None, None, None)?;
        let paths = req.layout.desktop()?;
        let path = paths.workspace;
        prepare(&req)?;
        verify(&path, req.layout, "desktop")?;
        let mut work = Workspaces::new(paths.history.clone())?;
        let (one, web, _) = work.open(&path, Router::new(), Router::new())?;
        let (two, _, _) = work.open(&path, Router::new(), Router::new())?;
        for label in [&one, &two] {
            let view = work.views.get_mut(label).unwrap();
            view.request = Some(WindowRequest::Launch(req.clone(), None));
            view.select(Some("main".into()));
        }
        work.remember(&one)?;
        work.exposure(&one, true)?;
        let share = select(req.layout, "desktop", &path)?;
        Connection::open(&share)?;
        let client = reqwest::blocking::Client::builder().no_proxy().build()?;
        client
            .post(format!("{}/main/data", web.origin))
            .bearer_auth(&web.token)
            .header("origin", &web.origin)
            .header("content-type", "text/turtle")
            .body("<urn:kept> <urn:p> <urn:o> .")
            .send()?
            .error_for_status()?;
        let (_, _, windows) = active(&work, &one)?;
        assert_eq!(windows.len(), 2);
        let inventory = flushed_inventory(work.check_local(&path)?)?;
        let settings = config::Config::inspect(req.layout.config()?, "desktop", &req.config)?;
        let mut server = work.freeze(&path)?;
        assert!(work.open(&path, Router::new(), Router::new()).is_err());
        assert!(work.views.is_empty());
        server.stop();
        server.join()?;
        assert!(Connection::open(&share).is_err());
        recovery::offline(&path, &inventory, || {
            settings.apply(
                "desktop",
                &req.config,
                Instant::now() + Duration::from_secs(60),
            )
        })?;
        assert!(!paths.history.exists());
        let mut reopened = Server::open(path, Router::new(), Router::new())?;
        let result = client
            .post(format!("{}/main/sparql", reopened.session.origin))
            .bearer_auth(&reopened.session.token)
            .header("origin", &reopened.session.origin)
            .header("content-type", "application/sparql-query")
            .header("accept", "application/sparql-results+json")
            .body("ASK { <urn:kept> <urn:p> <urn:o> }")
            .send()?
            .error_for_status()?;
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&result.bytes()?)?["boolean"],
            true
        );
        reopened.stop();
        reopened.join()
    }

    #[test]
    fn cancellation_replay_and_shutdown_timeout_do_not_authorize_a_wipe() -> Result<()> {
        use crate::workspace::WindowRequest;
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("workspace");
        initialize(&path, Layout::Native, "desktop")?;
        let mut work = Workspaces::new(temp.path().join("history"))?;
        let (tx, rx) = mpsc::channel();
        let bridge = Router::new().route(
            server::PREVIEW,
            post(
                move |Extension(window): Extension<server::Window>| async move {
                    tx.send(window).unwrap();
                    StatusCode::OK
                },
            ),
        );
        let (label, session, grant) = work.open(&path, Router::new(), bridge)?;
        let path = path.canonicalize()?;
        let req = Launch::resolve(vec![], None, None, Some(Target::Catalog(path.clone())))?;
        work.views.get_mut(&label).unwrap().request = Some(WindowRequest::Launch(req, None));
        reqwest::blocking::Client::builder()
            .no_proxy()
            .build()?
            .post(format!("{}{}", session.origin, server::PREVIEW))
            .bearer_auth(&session.token)
            .header("origin", &session.origin)
            .header("x-sparkles-window", &label)
            .header("x-sparkles-generation", grant.generation)
            .header("x-sparkles-capability", grant.capability)
            .send()?
            .error_for_status()?;
        let window = rx.recv_timeout(Duration::from_secs(2))?;
        let state = work.check_local(&path)?;
        let inventory = flushed_inventory(state.clone())?;
        let windows = active(&work, &label)?.2;
        let plan = || Plan {
            id: "once".into(),
            generation: window.generation,
            action: Action::Wipe,
            expires: Instant::now() + Duration::from_secs(60),
            snapshot: Snapshot {
                path: path.clone(),
                layout: Layout::Native,
                inventory: inventory.clone(),
                windows: windows.clone(),
                settings: None,
            },
        };
        let input = Commit { id: "once".into() };
        let phrase = Action::Wipe.phrase("desktop");
        for cancelled in [
            consent(false, &phrase, || panic!("second dialog opened"))?,
            consent(true, &phrase, || Ok(None))?,
            consent(true, &phrase, || Ok(Some("WIPE DATA desktop ".into())))?,
        ] {
            assert_eq!(
                complete_preview(&mut work, &window, plan(), cancelled)
                    .unwrap()
                    .status(),
                StatusCode::NO_CONTENT
            );
            assert!(matches!(
                consume(&mut work, &window, &input),
                Err(StatusCode::CONFLICT)
            ));
        }
        let confirmed = consent(true, &phrase, || Ok(Some(phrase.clone())))?;
        assert_eq!(
            complete_preview(&mut work, &window, plan(), confirmed)
                .unwrap()
                .status(),
            StatusCode::OK
        );
        let accepted = consume(&mut work, &window, &input).unwrap();
        assert!(matches!(
            consume(&mut work, &window, &input),
            Err(StatusCode::CONFLICT)
        ));
        let server = work.freeze(&path)?;
        let result = drain(server, Duration::ZERO, |pending| {
            work.retain_draining(path.clone(), pending)
        })
        .and_then(|()| recovery::wipe(&path, &accepted.snapshot.inventory, || Ok(())));
        assert!(result.unwrap_err().to_string().contains("deadline"));
        assert!(window.while_current(|| ()).is_none());
        assert!(!path.join(recovery::JOURNAL).exists());
        drop(state);
        work.frozen = false;
        work.begin_shutdown()
            .wait(|| panic!("server failed to drain"))?;
        assert_eq!(recovery::inspect(&path)?, inventory);
        Ok(())
    }

    #[test]
    fn single_use_generation_expiry_and_fresh_main() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("workspace");
        initialize(&path, Layout::Native, "desktop")?;
        let mut server = Server::open(path.clone(), Router::new(), Router::new())?;
        let token = server.session.token.clone();
        let original = server
            .state
            .upgrade()
            .unwrap()
            .catalog
            .info("main")
            .unwrap()
            .id;
        let inventory = recovery::inspect(&path)?;
        let mut plan = Plan {
            id: "once".into(),
            generation: 1,
            action: Action::Wipe,
            expires: Instant::now() + Duration::from_secs(60),
            snapshot: Snapshot {
                path: path.clone(),
                layout: Layout::Native,
                inventory,
                windows: vec![("one".into(), 1)],
                settings: None,
            },
        };
        assert!(plan.check("once", 2).is_err());
        assert!(plan.check("another", 1).is_err());
        plan.check("once", 1)?;
        plan.expires = Instant::now();
        assert!(plan.check("once", 1).is_err());
        let mut view = crate::workspace::View::new(path.clone());
        view.plan = Some(plan);
        let plan = view.plan.take().unwrap();
        assert!(view.plan.take().is_none());
        server.stop();
        server.join()?;
        let inventory = &plan.snapshot.inventory;
        let lock = fs::File::options()
            .read(true)
            .write(true)
            .open(path.join("databases/main/sparkles.lock"))?;
        lock.try_lock()?;
        assert!(recovery::wipe(&path, inventory, || Ok(())).is_err());
        assert!(!path.join(recovery::JOURNAL).exists());
        assert_eq!(&recovery::inspect(&path)?, inventory);
        drop(lock);
        recovery::wipe(&path, inventory, || Ok(()))?;
        let mut reopened = Server::open(path.clone(), Router::new(), Router::new())?;
        assert_ne!(reopened.session.token, token);
        let datasets = reopened.state.upgrade().unwrap().catalog.list();
        assert_eq!(datasets.len(), 1);
        assert_eq!(datasets[0].name, "main");
        assert_ne!(datasets[0].id, original);
        assert!(path.join("databases/main/CURRENT").is_file());
        reopened.stop();
        reopened.join()
    }
}

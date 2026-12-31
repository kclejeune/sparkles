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

fn separate(path: &Path, other: &Path) -> Result<()> {
    let other = if other.try_exists()? {
        other.canonicalize()?
    } else {
        other.into()
    };
    ensure!(
        !other.starts_with(path) && !path.starts_with(&other),
        "overlapping workspace"
    );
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
    let entries = deployment::client(&mut docs, false)?;
    let layout = if name == "desktop" {
        req.layout
    } else {
        let entry = entries.entries.get(name).context("unmanaged directory")?;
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
    for (other, entry) in entries.entries {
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

fn unlinked(path: &Path) -> Result<bool> {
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
    }
    Ok(true)
}

fn owner(path: &Path, layout: Layout, name: &str) -> Result<Owner> {
    ensure!(
        unlinked(path)? && !fs::metadata(path)?.permissions().readonly(),
        "linked or read-only workspace"
    );
    recovery::same_mount(path.parent().context("filesystem root")?, path)?;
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

#[derive(PartialEq)]
struct Snapshot {
    path: PathBuf,
    layout: Layout,
    windows: Vec<(String, u64)>,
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

fn active(work: &Workspaces, label: &str) -> Result<(Launch, PathBuf, Vec<(String, u64)>)> {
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
        Ok(path == expected.canonicalize()? && recovery::eligible(&path))
    };
    check().unwrap_or(false) && window.while_current(|| ()).is_some()
}

impl Plan {
    fn check(&self, id: &str, generation: u64) -> Result<()> {
        ensure!(
            self.id == id && self.generation == generation && Instant::now() < self.expires,
            "stale preview"
        );
        Ok(())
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

// No listener or application content in the confirmation window. Its
// navigation hook consumes button signals locally and denies all navigation.
fn confirm(app: &AppHandle, parent: &WebviewWindow, plan: &Plan, name: &str) -> Result<bool> {
    let label = plan.action.label();
    if !app
        .dialog()
        .message(plan.message(&crate::launch::request(app, parent.label()).context("closed")?))
        .parent(parent)
        .title(label)
        .buttons(MessageDialogButtons::OkCancelCustom(
            "Continue".into(),
            "Cancel".into(),
        ))
        .blocking_show()
    {
        return Ok(false);
    }
    let phrase = plan.action.phrase(name);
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
    Ok(typed.as_deref() == Some(&phrase))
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
    plan.check(&plan.id, window.generation)
        .map_err(|_| StatusCode::CONFLICT)?;
    if !confirmed {
        return Ok(StatusCode::NO_CONTENT.into_response());
    }
    let id = plan.id.clone();
    let mut work = workspaces(app);
    if active(&work, &window.label)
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

fn commit(
    app: &AppHandle,
    window: server::Window,
    input: Commit,
) -> Result<StatusCode, StatusCode> {
    // Consume the ticket even if the new inventory fails validation. A
    // workspace that changed after confirmation requires a fresh preview.
    let plan = workspaces(app)
        .views
        .get_mut(&window.label)
        .and_then(|v| v.plan.take());
    let Some(plan) = plan else {
        return Err(if eligible(app, &window) {
            StatusCode::CONFLICT
        } else {
            StatusCode::FORBIDDEN
        });
    };
    plan.check(&input.id, window.generation)
        .map_err(|_| StatusCode::CONFLICT)?;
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
        let result = execute(&app, server, req, plan, &windows);
        workspaces(&app).frozen = false;
        app.state::<closing::Guard>().release();
        if let Err(error) = result {
            for view in windows {
                let _ = view.set_enabled(true);
            }
            report(
                &app,
                Err(error.context(format!(
                    "Workspace closed. Check recovery at {} before reopening.",
                    current.path.display()
                ))),
            );
        }
    });
    Ok(StatusCode::ACCEPTED)
}

fn execute(
    app: &AppHandle,
    mut server: server::Server,
    mut req: Launch,
    plan: Plan,
    windows: &[WebviewWindow],
) -> Result<()> {
    server.stop();
    match server.completion(server::SHUTDOWN_WAIT) {
        Some(result) => result?,
        None => {
            workspaces(app).retain_draining(plan.snapshot.path.clone(), server);
            bail!("Workspace shutdown exceeded the deadline. Start a new preview.")
        }
    }
    let snapshot = &plan.snapshot;
    let path = &snapshot.path;
    let name = &req.selected.name;
    let ready = || -> Result<()> {
        plan.check(&plan.id, plan.generation)?;
        ensure!(
            {
                let (expected, layout) = managed(&req)?;
                expected.canonicalize()? == *path && layout == snapshot.layout
            },
            "workspace changed"
        );
        verify(path, snapshot.layout, name)
    };
    if let Some(settings) = &snapshot.settings {
        let config_dir = snapshot.layout.config()?;
        recovery::offline(path, &snapshot.inventory, || {
            ready()?;
            settings.apply(name, &req.config)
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
            crate::open_window(app, &folder.into_path()?)?;
        } else {
            crate::open_request(app, req)?;
        }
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
mod tests {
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
        if std::env::var_os("SPARKLES_RESET_TEST").is_none() {
            let home = tempfile::tempdir()?;
            let result = std::process::Command::new(std::env::current_exe()?)
                .args([
                    "--exact",
                    "reset::tests::reset_preserves_triples_and_revokes_all_windows",
                    "--nocapture",
                ])
                .env("SPARKLES_RESET_TEST", "1")
                .env("HOME", home.path())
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
            view.request = Some(WindowRequest::Launch(req.clone()));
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
        recovery::offline(&path, &inventory, || settings.apply("desktop", &req.config))?;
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

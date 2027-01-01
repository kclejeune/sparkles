#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
#![recursion_limit = "512"]

mod closing;
mod launch;
mod reset;
mod transport;
mod updates;
use sparkles_runtime::config::{
    instances::Environment,
    launch::{Launch, Target, ipc},
};
mod download;
mod embedded;
#[cfg(target_os = "macos")]
mod macos;
mod menu;
mod server;
mod workspace;

use anyhow::{Context, Result};
use axum::{
    Extension, Json, Router,
    http::{StatusCode, Uri, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use sparkles_runtime::config::layout::{Layout, populated_alternative};
use std::{
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard},
};
use tauri::{
    AppHandle, DragDropEvent, Manager, RunEvent, Url, WebviewUrl, WebviewWindow,
    WebviewWindowBuilder, WindowEvent, webview::NewWindowResponse,
};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogResult};
use tauri_plugin_opener::OpenerExt;
use workspace::{WindowRequest, Workspaces};

fn workspaces(app: &AppHandle) -> MutexGuard<'_, Workspaces> {
    app.state::<Mutex<Workspaces>>().inner().lock().unwrap()
}

fn report(app: &AppHandle, result: Result<()>) {
    if let Err(e) = result {
        app.dialog()
            .message(format!("{e:#}"))
            .title("Sparkles")
            .show(|_| {});
    }
}

fn active(app: &AppHandle) -> Option<WebviewWindow> {
    let windows = app.webview_windows();
    // A native menu or the OS file manager may have taken focus.
    let last = app
        .try_state::<Mutex<Workspaces>>()
        .and_then(|work| work.lock().unwrap().last_focused.clone());
    windows
        .values()
        .find(|w| w.is_focused().unwrap_or(false))
        .or_else(|| last.as_ref().and_then(|label| windows.get(label)))
        .or_else(|| windows.values().next())
        .cloned()
}

fn imports(window: &WebviewWindow, paths: Vec<PathBuf>) {
    let app = window.app_handle();
    let (session, dataset) = {
        let mut work = workspaces(app);
        if work.frozen {
            return;
        }
        if work
            .session(window.label())
            .is_some_and(|session| session.remote)
        {
            return report(
                app,
                Err(anyhow::anyhow!("Native imports require a local workspace")),
            );
        }
        let Some(view) = work.views.get_mut(window.label()) else {
            return;
        };
        let Some(dataset) = view.dataset.clone() else {
            view.pending.extend(paths);
            return;
        };
        (work.session(window.label()).unwrap().clone(), dataset)
    };
    let names = paths
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join("\n");
    let window = window.clone();
    app.dialog()
        .message(format!(
            "Append these files to /{dataset} on the main branch?\n\n{names}"
        ))
        .parent(&window)
        .title("Import RDF")
        .buttons(MessageDialogButtons::OkCancel)
        .show(move |yes| {
            if !yes {
                return;
            }
            tauri::async_runtime::spawn(async move {
                for path in paths {
                    {
                        let work = workspaces(window.app_handle());
                        if work.frozen || !work.views.contains_key(window.label()) {
                            return;
                        }
                    }
                    if let Err(e) = session.import(&dataset, &path).await {
                        return report(
                            window.app_handle(),
                            Err(e.context(format!("Could not import {}", path.display()))),
                        );
                    }
                }
                window
                    .dialog()
                    .message(format!("Imported into /{dataset}."))
                    .parent(&window)
                    .show(|_| {});
            });
        });
}

#[derive(serde::Deserialize)]
struct Update {
    label: String,
    dataset: Option<String>,
    theme: String,
}

fn bridge(app: AppHandle) -> Router {
    let save = app.clone();
    let routes =
        download::routes(move |window, name, body| download::dialog(save, window, name, body));
    let routes = reset::routes(app.clone(), routes);
    launch::routes(
        app.clone(),
        with_view(routes, move |view, update| update_view(app, view, update)),
    )
}

fn with_view(
    routes: Router,
    apply: impl FnOnce(server::Window, Update) -> StatusCode + Clone + Send + Sync + 'static,
) -> Router {
    routes.route(
        server::VIEW,
        post(
            move |Extension(view): Extension<server::Window>, Json(update): Json<Update>| async move {
                if view.label != update.label {
                    return StatusCode::FORBIDDEN;
                }
                // A simultaneous reopen may be waiting on a draining workspace.
                // Keep the HTTP runtime free to cancel this request during shutdown.
                tauri::async_runtime::spawn_blocking(move || apply(view, update))
                    .await
                    .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
            },
        ),
    )
}

fn update_view(app: AppHandle, access: server::Window, update: Update) -> StatusCode {
    let Some(window) = app.get_webview_window(&access.label) else {
        return StatusCode::CONFLICT;
    };
    let paths = {
        let mut work = workspaces(&app);
        let Some(view) = work.views.get_mut(&access.label) else {
            return StatusCode::CONFLICT;
        };
        let Some(paths) = access.while_current(|| view.select(update.dataset)) else {
            return StatusCode::CONFLICT;
        };
        paths
    };
    let theme = match update.theme.as_str() {
        "dark" => Some(tauri::Theme::Dark),
        "light" => Some(tauri::Theme::Light),
        _ => None,
    };
    let _ = window.set_theme(theme);
    if !paths.is_empty() {
        imports(&window, paths);
    }
    // A smoke run only succeeds once the real workbench has mounted and
    // selected its initial dataset through the authenticated API.
    #[cfg(debug_assertions)]
    if std::env::var_os("SPARKLES_DESKTOP_SMOKE").is_some() {
        let _ = window.eval_with_callback(include_str!("smoke.js"), move |result| {
            eprintln!("Sparkles desktop smoke: {result}");
            app.exit(if result == "true" { 0 } else { 1 });
        });
    }
    StatusCode::NO_CONTENT
}

fn assets(app: &AppHandle) -> Router {
    let resolver = std::sync::Arc::new(app.asset_resolver());
    let serve = move |uri: Uri| async move {
        let Some(asset) = resolver.get(uri.path().trim_start_matches("/ui/").to_owned()) else {
            return StatusCode::NOT_FOUND.into_response();
        };
        let mut response: Response =
            ([(header::CONTENT_TYPE, asset.mime_type)], asset.bytes).into_response();
        if let Some(csp) = asset.csp_header {
            response
                .headers_mut()
                .insert(header::CONTENT_SECURITY_POLICY, csp.parse().unwrap());
        }
        response
    };
    Router::new()
        .route("/ui/", get(serve.clone()))
        .route("/ui/{*asset}", get(serve))
}

fn external(app: &AppHandle, url: &Url) {
    if matches!(url.scheme(), "https" | "http" | "mailto") {
        report(
            app,
            app.opener()
                .open_url(url.as_str(), None::<&str>)
                .map_err(Into::into),
        );
    }
}

fn close(app: &AppHandle, label: &str) {
    workspaces(app).close(label);
}

// Exit cannot be prevented and the event loop cannot service more dialogs.
// Join an existing drain or start it here if the OS skipped ExitRequested.
fn drain_on_exit(work: &Mutex<Workspaces>) -> Result<()> {
    let shutdown = work.lock().unwrap().begin_shutdown();
    shutdown.wait(|| eprintln!("Sparkles is still waiting for workspace shutdown"))
}

fn trusted_navigation(shell: &Url, url: &Url) -> bool {
    url.scheme() == "http"
        && url.origin() == shell.origin()
        && url.username().is_empty()
        && url.password().is_none()
        && url.path().starts_with("/ui/")
        && !url.path().to_ascii_lowercase().contains("%2f")
        && !url.path().to_ascii_lowercase().contains("%5c")
}

fn open_window(app: &AppHandle, path: &Path) -> Result<()> {
    open_request(app, folder_request(path)?)
}

fn folder_request(path: &Path) -> Result<Launch> {
    Launch::resolve(
        vec![],
        None,
        None,
        Some(Target::Catalog(path.canonicalize()?)),
    )
}

fn open_request(app: &AppHandle, request: Launch) -> Result<()> {
    open_request_with_history(app, request, None)
}

fn open_request_with_history(
    app: &AppHandle,
    request: Launch,
    history: Option<Layout>,
) -> Result<()> {
    open_titled(app, request, history, None)
}

// A window opened from another with the same request passes on its title, since
// a request attached to a local server no longer names the workspace.
fn open_titled(
    app: &AppHandle,
    request: Launch,
    history: Option<Layout>,
    carried: Option<String>,
) -> Result<()> {
    let choice = &request.selected;
    choice.validate()?;
    let title = choice.display();
    let mut work = workspaces(app);
    anyhow::ensure!(!work.frozen, "Local recovery in progress");
    reset::prepare(&request)?;
    let opened = match work.open_target(choice.target.clone(), assets(app), bridge(app.clone())) {
        Ok(opened) => opened,
        Err(error) => {
            drop(work);
            use sparkles_runtime::config::session::{Running, discover};
            let Some(owner) = matches!(choice.target, Target::Catalog(_))
                .then(|| discover(&error))
                .flatten()
            else {
                return Err(error.context(format!("Could not open {title}")));
            };
            let message = match &owner {
                Running::Server(base) => {
                    format!("{title} is busy. Connect to {base} with its normal login?")
                }
                Running::Desktop(shared) => format!(
                    "{title} is busy. Connect to {} for data access only?",
                    shared.target()
                ),
            };
            if !app
                .dialog()
                .message(message)
                .title("Connect to running local server")
                .buttons(MessageDialogButtons::OkCancel)
                .blocking_show()
            {
                return Err(error.context(format!("Could not open {title}")));
            }
            match owner {
                Running::Server(base) => {
                    anyhow::ensure!(
                        matches!(discover(&error),Some(Running::Server(current)) if current==base),
                        "Local server changed"
                    );
                    let (attached, title) = attach(request, base, &managed_workspaces());
                    return open_titled(app, attached, None, Some(title));
                }
                Running::Desktop(shared) => {
                    return open_shared(app, shared, choice.dataset.clone());
                }
            }
        }
    };
    let dataset = choice.dataset.clone();
    let title = carried.unwrap_or_else(|| window_title(&request, &managed_workspaces()));
    let view = work.views.get_mut(&opened.0).unwrap();
    view.request = Some(WindowRequest::Launch(request, history));
    view.title = Some(title.clone());
    drop(work);
    show_window(app, opened, title, dataset)
}

// The verified server runs on this machine, so the window stays local even when
// an explicit path gave the request no environment. The title comes from the
// workspace, before the server's URL and the environment replace its details.
fn attach(mut request: Launch, base: String, managed: &[PathBuf]) -> (Launch, String) {
    let title = window_title(&request, managed);
    request.selected.target = Target::Remote(base);
    request.selected.environment = Some(Environment::Local);
    request.selected.alternative = None;
    (request, title)
}

// Either layout can hold the workspace that opens without an explicit choice.
fn managed_workspaces() -> Vec<PathBuf> {
    [Layout::Native, Layout::Xdg]
        .into_iter()
        .filter_map(|layout| Some(layout.desktop().ok()?.workspace))
        .collect()
}

// Errors and dialogs keep the full path from Choice::display. The title bar
// shows only what tells one window from another.
fn window_title(request: &Launch, managed: &[PathBuf]) -> String {
    let choice = &request.selected;
    // An unnamed choice carries a placeholder such as "local" or "remote",
    // which an instance can also use as its name. Only an explicit path or URL
    // has no environment, and it stays unnamed even when an instance has the
    // same target.
    let named = choice.environment.is_some()
        && request
            .choices
            .get(&choice.name)
            .is_some_and(|entry| entry.target == choice.target);
    // A configured name wins even when its dataDir is a default workspace.
    if named {
        return format!("Sparkles — {}", choice.name);
    }
    let same = |a: &Path, b: &Path| {
        // Recent workspaces are canonical and the default path may not be.
        a == b || matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
    };
    if let Target::Catalog(path) = &choice.target
        && managed.iter().any(|dir| same(path, dir))
    {
        return "Sparkles".into();
    }
    let label = match &choice.target {
        Target::Remote(url) => Some(url.clone()),
        Target::Catalog(path) | Target::Store(path) => path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned()),
    };
    label.map_or_else(|| "Sparkles".into(), |label| format!("Sparkles — {label}"))
}

fn open_shared(
    app: &AppHandle,
    owner: sparkles_runtime::config::session::DesktopOwner,
    dataset: Option<String>,
) -> Result<()> {
    // Only the view notification is local. This shell has no save,
    // exposure, switch or recovery handlers, including on duplication.
    let handle = app.clone();
    let view = with_view(Router::new(), move |view, update| {
        update_view(handle, view, update)
    });
    let title = format!("Sparkles — {}", owner.target());
    let opened = workspaces(app).open_shared(owner, dataset.clone(), assets(app), view)?;
    show_window(app, opened, title, dataset)
}

fn show_window(
    app: &AppHandle,
    (label, session, grant): (String, server::Session, server::Grant),
    title: String,
    dataset: Option<String>,
) -> Result<()> {
    let url = Url::parse(&format!("{}/ui/", session.origin))?;
    let dataset = serde_json::to_string(&dataset)?;
    let init = include_str!("initialize.js")
        .replace("__ORIGIN__", &session.origin)
        .replace("__TOKEN__", &session.token)
        .replace("__LABEL__", &label)
        .replace("__CAPABILITY__", &grant.capability)
        .replace("__GENERATION__", &grant.generation.to_string())
        .replace("'__DATASET__'", &dataset);
    let nav = app.clone();
    let popup = app.clone();
    let shell = url.clone();
    let result = WebviewWindowBuilder::new(app, &label, WebviewUrl::External(url))
        .title(title)
        .inner_size(1240., 820.)
        .min_inner_size(760., 500.)
        .initialization_script(init)
        .on_navigation(move |url| {
            if url.origin() == shell.origin() {
                return trusted_navigation(&shell, url);
            }
            external(&nav, url);
            false
        })
        .on_new_window(move |url, _| {
            external(&popup, &url);
            NewWindowResponse::Deny
        })
        .build();
    if let Err(e) = result {
        close(app, &label);
        return Err(e.into());
    }
    let saved = workspaces(app).remember(&label);
    report(app, saved);
    menu::refresh(app)
}

// The single-instance callback and macOS Opened can run before setup.
// Serialize the handoff so an invocation cannot miss the first window.
#[derive(Default)]
struct LaunchFiles {
    ready: bool,
    pending: Vec<PathBuf>,
}

impl LaunchFiles {
    fn receive(&mut self, paths: Vec<PathBuf>) -> Option<Vec<PathBuf>> {
        if self.ready {
            Some(paths)
        } else {
            self.pending.extend(paths);
            None
        }
    }

    fn ready(&mut self) -> Vec<PathBuf> {
        self.ready = true;
        std::mem::take(&mut self.pending)
    }
}

fn open_files(app: &AppHandle, paths: Vec<PathBuf>) {
    let Some(paths) = app
        .state::<Mutex<LaunchFiles>>()
        .lock()
        .unwrap()
        .receive(paths)
    else {
        return;
    };
    if let Some(window) = active(app) {
        let _ = window.unminimize();
        let _ = window.set_focus();
        if !paths.is_empty() {
            imports(&window, paths);
        }
    }
}

fn launch(app: &AppHandle, request: Launch, pending: Option<ipc::Pending>) -> Result<()> {
    let layout = workspace::effective_layout(&request)?;
    reset::config::recover(&layout.config()?)?;
    let history = layout.desktop()?.history;
    updates::setup(app)?;
    app.manage(Mutex::new(Workspaces::new(history)?));
    if let Some(pending) = pending {
        launch::handoff(app, pending)?;
    } else {
        open_request(app, request)?;
    }
    let files = app.state::<Mutex<LaunchFiles>>().lock().unwrap().ready();
    open_files(app, files);
    updates::check(app, false);
    // A second invocation can arrive between initial discovery and installing
    // Workspaces. Its callback then leaves the typed request for setup.
    if let Some(next) = ipc::receive()? {
        report(app, launch::handoff(app, next));
    }
    Ok(())
}

fn choose_workspace(app: &AppHandle, config: Vec<PathBuf>) -> Result<()> {
    if let Some(pending) = ipc::receive()? {
        return launch(app, pending.request.clone(), Some(pending));
    }
    let mut request = Launch::resolve(config, None, None, None)?;
    if let Target::Catalog(dir) = &request.selected.target
        && let Some(other) = request.selected.alternative.take()
        && populated_alternative(dir, &other)?
    {
        let handle = app.clone();
        let layout = workspace::effective_layout(&request)?;
        let selected = layout.desktop()?;
        let alternate = layout.other().desktop()?;
        app.dialog().message(format!("Another layout contains data. No files will be moved.\n\nYes opens {}. History: {}\nNo opens {}. History: {}",dir.display(),selected.history.display(),other.display(),alternate.history.display()))
            .title("Choose a Sparkles workspace").buttons(MessageDialogButtons::YesNoCancel)
            .show_with_result(move|choice|{
                match choice{
                    MessageDialogResult::Yes=>(),
                    MessageDialogResult::No=>{request.selected.target=Target::Catalog(other);request.layout=layout.other();},
                    _=>return handle.exit(0),
                }
                tauri::async_runtime::spawn_blocking(move||{
                    if let Err(e)=launch(&handle,request,None){
                        let exit=handle.clone();
                        handle.dialog().message(format!("{e:#}")).show(move |_|exit.exit(1));
                    }
                });
            });
        return Ok(());
    }
    launch(app, request, None)
}

// A configuration argument must never reach the RDF import queue, even on
// a second invocation forwarded by the single-instance plugin.
fn launch_args(
    mut args: impl Iterator<Item = std::ffi::OsString>,
) -> Result<(Vec<PathBuf>, Vec<PathBuf>)> {
    let mut config = Vec::new();
    let mut files = Vec::new();
    while let Some(arg) = args.next() {
        if arg == "--" {
            files.extend(args.map(PathBuf::from));
            break;
        }
        let path = if arg == "--config" {
            args.next().context("Expected a path after --config")?
        } else if let Some(path) = arg.to_str().and_then(|v| v.strip_prefix("--config=")) {
            path.into()
        } else {
            files.push(arg.into());
            continue;
        };
        anyhow::ensure!(!path.is_empty(), "Expected a path after --config");
        config.push(path.into());
    }
    Ok((config, files))
}

fn main() -> Result<()> {
    embedded::convert_child(std::env::args_os().skip(1));
    let (config, pending) = launch_args(std::env::args_os().skip(1))?;
    // macOS delivers file associations in RunEvent::Opened.
    let pending = if cfg!(target_os = "macos") {
        vec![]
    } else {
        pending
    };
    // Desktop never installs the CLI's ambient TLS client identities.
    sparkles_tls::client::set_ambient(Default::default());
    tauri::Builder::default()
        .manage(Mutex::new(LaunchFiles {
            ready: false,
            pending,
        }))
        .manage(closing::Guard::default())
        .plugin(tauri_plugin_single_instance::init(|app, args, cwd| {
            let result = launch_args(args.into_iter().skip(1).map(Into::into)).and_then(
                |(config, files)| {
                    anyhow::ensure!(
                        config.is_empty(),
                        "Quit Sparkles before selecting another configuration"
                    );
                    if files.is_empty()
                        && app.try_state::<Mutex<Workspaces>>().is_some()
                        && let Some(pending) = ipc::receive()?
                    {
                        let handle = app.clone();
                        tauri::async_runtime::spawn_blocking(move || {
                            report(&handle, launch::handoff(&handle, pending))
                        });
                        return Ok(());
                    }
                    open_files(
                        app,
                        files.into_iter().map(|p| Path::new(&cwd).join(p)).collect(),
                    );
                    Ok(())
                },
            );
            report(app, result);
        }))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(
            tauri_plugin_opener::Builder::new()
                .open_js_links_on_click(false)
                .build(),
        )
        .setup(move |app| {
            #[cfg(target_os = "macos")]
            macos::install(app.handle())?;
            // A verified lock conflict may need a native consent dialog.
            let handle = app.handle().clone();
            tauri::async_runtime::spawn_blocking(move || {
                if let Err(e) = choose_workspace(&handle, config) {
                    let exit = handle.clone();
                    handle
                        .dialog()
                        .message(format!("{e:#}"))
                        .show(move |_| exit.exit(1));
                }
            });
            Ok(())
        })
        .on_menu_event(|app, event| report(app, menu::handle(app, event.id().as_ref())))
        .build(tauri::generate_context!())?
        .run(|app, event| match event {
            RunEvent::WindowEvent {
                label,
                event: WindowEvent::DragDrop(DragDropEvent::Drop { paths, .. }),
                ..
            } => {
                if let Some(window) = app.get_webview_window(&label) {
                    imports(&window, paths);
                }
            }
            RunEvent::WindowEvent {
                label,
                event: WindowEvent::Focused(true),
                ..
            } => {
                let changed = workspaces(app).focus(label);
                if changed {
                    report(app, menu::refresh(app));
                }
            }
            RunEvent::WindowEvent {
                label,
                event: WindowEvent::CloseRequested { api, .. },
                ..
            } => {
                if label == "reset-confirm" {
                    return;
                }
                api.prevent_close();
                closing::request(app, Some(&label), 0);
            }
            RunEvent::ExitRequested { api, code, .. }
                if app.try_state::<Mutex<Workspaces>>().is_some()
                    && !app.state::<closing::Guard>().approved() =>
            {
                api.prevent_exit();
                closing::request(app, None, code.unwrap_or(0));
            }
            RunEvent::Exit => {
                if let Some(work) = app.try_state::<Mutex<Workspaces>>()
                    && let Err(e) = drain_on_exit(&work)
                {
                    eprintln!("Sparkles shutdown: {e:#}");
                }
            }
            RunEvent::WindowEvent {
                label,
                event: WindowEvent::Destroyed,
                ..
            } => close(app, &label),
            #[cfg(target_os = "macos")]
            RunEvent::Opened { urls } => open_files(
                app,
                urls.into_iter()
                    .filter_map(|u| u.to_file_path().ok())
                    .collect(),
            ),
            RunEvent::MainEventsCleared => {
                if let Some(work) = app.try_state::<Mutex<Workspaces>>() {
                    let result = work
                        .try_lock()
                        .map(|mut work| work.reap(std::time::Duration::ZERO));
                    if let Ok(result) = result {
                        report(app, result);
                    }
                }
            }
            _ => {}
        });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_layout_accepts_shared_server_limits_but_rejects_unknown_fields() -> Result<()> {
        use sparkles_runtime::config::layout::Layout;

        let dir = tempfile::tempdir()?;
        let path = dir.path().join("sparkles.json");
        let roots = sparkles_runtime::config::layout::Roots::discover(vec![path.clone()])?;
        std::fs::write(
            &path,
            r#"{"version":1,"storage":{"layout":"xdg"},"server":{"backupMaxTasks":2}}"#,
        )?;
        assert_eq!(roots.desktop_layout()?, Layout::Xdg);

        std::fs::write(&path, r#"{"version":1,"storag":{"layout":"xdg"}}"#)?;
        let error = roots.desktop_layout().unwrap_err();
        assert!(format!("{error:#}").contains("storag"), "{error:#}");
        Ok(())
    }

    #[test]
    fn window_titles_name_the_workspace_without_its_path() -> Result<()> {
        use sparkles_runtime::config::launch::Choice;

        let dir = tempfile::tempdir()?;
        let managed = dir.path().join("Application Support/app/workspace");
        let custom = dir.path().join("my-kg");
        let choice = |name: &str, target: Target| Choice {
            environment: match target {
                Target::Remote(_) if name == "remote" => None,
                Target::Remote(_) => Some(Environment::Prod),
                Target::Catalog(_) | Target::Store(_) => Some(Environment::Local),
            },
            target,
            name: name.into(),
            dataset: None,
            alternative: None,
        };
        let remote = || Target::Remote("https://example.org/kg".into());
        let title = |selected: Choice| {
            let request = Launch {
                config: vec![],
                selected,
                choices: [
                    choice("production", remote()),
                    choice("local", Target::Catalog(dir.path().join("other"))),
                ]
                .into_iter()
                .map(|entry| (entry.name.clone(), entry))
                .collect(),
                layout: Layout::Native,
            };
            window_title(&request, std::slice::from_ref(&managed))
        };
        // The first launch names the workspace before its directory exists.
        let default = || choice("desktop", Target::Catalog(managed.clone()));
        assert_eq!(title(default()), "Sparkles");
        std::fs::create_dir_all(&managed)?;
        assert_eq!(title(default()), "Sparkles");
        // Another spelling of the same directory is still the default.
        let indirect = managed.join("../workspace");
        assert_eq!(
            title(choice("local", Target::Catalog(indirect))),
            "Sparkles"
        );

        for target in [Target::Catalog(custom.clone()), Target::Store(custom)] {
            assert_eq!(title(choice("local", target)), "Sparkles — my-kg");
        }
        let root = Target::Catalog(PathBuf::from("/"));
        assert_eq!(title(choice("local", root)), "Sparkles");

        assert_eq!(
            title(choice("production", remote())),
            "Sparkles — production"
        );
        assert_eq!(
            title(choice("remote", remote())),
            "Sparkles — https://example.org/kg"
        );
        Ok(())
    }

    fn write_instances(dir: &Path, instances: serde_json::Value) -> Result<Vec<PathBuf>> {
        let path = dir.join("sparkles.json");
        let config = serde_json::json!({"version": 1, "instances": instances});
        std::fs::write(&path, serde_json::to_vec(&config)?)?;
        Ok(vec![path])
    }

    #[test]
    fn instance_in_a_default_workspace_keeps_its_name_in_the_title() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let managed = dir.path().join("workspace");
        let desk = serde_json::json!({
            "desk": {"kind": "embedded", "environment": "local", "dataDir": managed},
        });
        let config = write_instances(dir.path(), desk)?;
        let request = Launch::resolve(config, Some("desk".into()), None, None)?;
        assert_eq!(request.selected.target, Target::Catalog(managed.clone()));
        assert_eq!(window_title(&request, &[managed]), "Sparkles — desk");
        Ok(())
    }

    #[test]
    fn explicit_url_is_not_titled_as_an_instance_named_remote() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let url = "https://example.org/kg";
        let remote = serde_json::json!({
            "remote": {"kind": "remote", "environment": "prod", "url": url},
        });
        let config = write_instances(dir.path(), remote)?;
        let explicit = Launch::resolve(config.clone(), None, Some(url.into()), None)?;
        // Both selections differ only in their environment.
        let instance = Launch::resolve(config, Some("remote".into()), None, None)?;
        assert_eq!(explicit.selected.name, instance.selected.name);
        assert_eq!(explicit.selected.target, instance.selected.target);
        assert_eq!(
            window_title(&explicit, &[]),
            "Sparkles — https://example.org/kg"
        );
        assert_eq!(window_title(&instance, &[]), "Sparkles — remote");
        Ok(())
    }

    #[test]
    fn explicit_path_is_not_titled_as_an_instance_named_local() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let managed = dir.path().join("workspace");
        let local = serde_json::json!({
            "local": {"kind": "embedded", "environment": "local", "dataDir": managed},
        });
        let config = write_instances(dir.path(), local)?;
        let path = Target::Catalog(managed.clone());
        let explicit = Launch::resolve(config.clone(), None, None, Some(path))?;
        let instance = Launch::resolve(config, Some("local".into()), None, None)?;
        assert_eq!(explicit.selected.name, instance.selected.name);
        assert_eq!(explicit.selected.target, instance.selected.target);
        // The CLI hands its selection to a running desktop as JSON.
        let explicit: Launch = serde_json::from_slice(&serde_json::to_vec(&explicit)?)?;
        let managed = [managed];
        assert_eq!(window_title(&explicit, &managed), "Sparkles");
        assert_eq!(window_title(&instance, &managed), "Sparkles — local");
        // The workbench still labels both as local.
        for request in [&explicit, &instance] {
            let current = launch::describe(&request.selected);
            assert_eq!(current["environment"], "local");
        }
        Ok(())
    }

    #[test]
    fn attached_local_server_keeps_the_local_badge_and_workspace_title() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let managed = dir.path().join("workspace");
        let custom = dir.path().join("my-kg");
        let base = "http://127.0.0.1:3030";
        // An instance named like the placeholder may even have the server's URL.
        let instances = serde_json::json!({
            "local": {"kind": "remote", "environment": "local", "url": base},
            "desk": {"kind": "embedded", "environment": "local", "dataDir": custom},
        });
        let config = write_instances(dir.path(), instances)?;
        let explicit = |path: &Path| {
            let target = Target::Catalog(path.to_owned());
            Launch::resolve(config.clone(), None, None, Some(target))
        };
        let desk = Launch::resolve(config.clone(), Some("desk".into()), None, None)?;
        for (request, expected) in [
            (explicit(&managed)?, "Sparkles"),
            (explicit(&custom)?, "Sparkles — my-kg"),
            (desk, "Sparkles — desk"),
        ] {
            let (attached, title) = attach(request, base.into(), std::slice::from_ref(&managed));
            assert_eq!(title, expected);
            assert_eq!(attached.selected.target, Target::Remote(base.into()));
            let current = launch::describe(&attached.selected);
            assert_eq!(current["environment"], "local");
            assert_eq!(current["uiBase"], format!("{base}/ui/"));
        }
        Ok(())
    }

    #[test]
    fn explicit_roots_never_become_imports() -> Result<()> {
        let (config, files) = launch_args(
            [
                "--config",
                "one.yml",
                "a.rdf",
                "--config=two.json",
                "--",
                "--config.ttl",
            ]
            .into_iter()
            .map(Into::into),
        )?;
        assert_eq!(
            config,
            [PathBuf::from("one.yml"), PathBuf::from("two.json")]
        );
        assert_eq!(
            files,
            [PathBuf::from("a.rdf"), PathBuf::from("--config.ttl")]
        );
        assert!(launch_args(["--config"].into_iter().map(Into::into)).is_err());
        Ok(())
    }

    #[test]
    fn only_local_workbench_navigation_is_trusted() {
        let shell = Url::parse("http://127.0.0.1:1234/ui/").unwrap();
        assert!(trusted_navigation(
            &shell,
            &shell.join("datasets/main?tab=query").unwrap()
        ));
        for target in [
            "https://example.org/ui/",
            "http://127.0.0.1:4321/ui/",
            "http://user@127.0.0.1:1234/ui/",
            "/ui/../main/data",
            "/ui/%2fmain",
            "/ui/%5cmain",
            "/_desktop/v1/view",
            "/api/v1/auth/me",
            "blob:http://127.0.0.1:1234/ui/",
        ] {
            assert!(
                !trusted_navigation(&shell, &shell.join(target).unwrap()),
                "{target}"
            );
        }
    }

    #[test]
    fn cold_start_files_wait_for_window_and_selected_dataset() {
        let mut launch = LaunchFiles::default();
        let file = PathBuf::from("ontology.owl");
        assert!(launch.receive(vec![file.clone()]).is_none());
        let mut view = workspace::View::new(PathBuf::new());
        view.pending = launch.ready();
        assert!(view.select(None).is_empty());
        assert_eq!(view.select(Some("main".into())), vec![file]);
        assert!(view.select(Some("second".into())).is_empty());
    }

    #[test]
    fn second_invocation_during_setup_preserves_both_selections() {
        let mut launch = LaunchFiles::default();
        let first = PathBuf::from("one.rdf");
        let second = PathBuf::from("two.ttl");
        assert!(launch.receive(vec![first.clone()]).is_none());
        assert!(launch.receive(vec![second.clone()]).is_none());
        assert_eq!(launch.ready(), vec![first.clone(), second]);
        assert_eq!(launch.receive(vec![first.clone()]), Some(vec![first]));
        assert!(launch.pending.is_empty());
    }
}

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
#![recursion_limit = "512"]

mod closing;
mod download;
#[cfg(target_os = "macos")]
mod macos;
mod menu;
mod server;
mod workspace;

use anyhow::{Context, Result};
use axum::{
    Json, Router,
    http::{HeaderMap, StatusCode, Uri, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use std::{
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard},
};
use tauri::{
    AppHandle, DragDropEvent, Manager, RunEvent, Url, WebviewUrl, WebviewWindow,
    WebviewWindowBuilder, WindowEvent, webview::NewWindowResponse,
};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons};
use tauri_plugin_opener::OpenerExt;
use workspace::Workspaces;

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
    download::routes(app.clone()).route(
        "/$/desktop/view",
        post(
            move |headers: HeaderMap, Json(update): Json<Update>| async move {
                // A simultaneous reopen may be waiting on a draining workspace.
                // Keep the HTTP runtime free to cancel this request during shutdown.
                tauri::async_runtime::spawn_blocking(move || update_view(app, headers, update))
                    .await
                    .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
            },
        ),
    )
}

fn update_view(app: AppHandle, headers: HeaderMap, update: Update) -> StatusCode {
    let Some(window) = app.get_webview_window(&update.label) else {
        return StatusCode::NOT_FOUND;
    };
    let paths = {
        let mut work = workspaces(&app);
        let Some(session) = work.session(&update.label) else {
            return StatusCode::NOT_FOUND;
        };
        if headers.get(header::HOST).and_then(|v| v.to_str().ok())
            != session.origin.strip_prefix("http://")
        {
            return StatusCode::FORBIDDEN;
        }
        let view = work.views.get_mut(&update.label).unwrap();
        view.select(update.dataset)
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

fn open_window(app: &AppHandle, path: &Path) -> Result<()> {
    let (label, session) = workspaces(app)
        .open(path, assets(app), bridge(app.clone()))
        .with_context(|| format!("Could not open {}", path.display()))?;
    let url = Url::parse(&format!("{}/ui/", session.origin))?;
    let init = include_str!("initialize.js")
        .replace("__ORIGIN__", &session.origin)
        .replace("__TOKEN__", &session.token)
        .replace("__LABEL__", &label);
    let nav = app.clone();
    let popup = app.clone();
    let origin = url.origin();
    let result = WebviewWindowBuilder::new(app, &label, WebviewUrl::External(url))
        .title(format!("Sparkles — {}", path.display()))
        .inner_size(1240., 820.)
        .min_inner_size(760., 500.)
        .initialization_script(init)
        .on_navigation(move |url| {
            if url.origin() == origin {
                return url.path().starts_with("/ui/");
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

fn main() -> Result<()> {
    #[cfg(target_os = "macos")]
    let pending = vec![]; // macOS delivers paths in RunEvent::Opened.
    #[cfg(not(target_os = "macos"))]
    let pending = std::env::args_os().skip(1).map(PathBuf::from).collect();
    tauri::Builder::default()
        .manage(Mutex::new(LaunchFiles {
            ready: false,
            pending,
        }))
        .manage(closing::Guard::default())
        .plugin(tauri_plugin_single_instance::init(|app, args, cwd| {
            let paths = args
                .into_iter()
                .skip(1)
                .map(|p| Path::new(&cwd).join(p))
                .collect();
            open_files(app, paths);
        }))
        .plugin(tauri_plugin_dialog::init())
        .plugin(
            tauri_plugin_opener::Builder::new()
                .open_js_links_on_click(false)
                .build(),
        )
        .setup(|app| {
            let history = app.path().app_config_dir()?.join("recent.json");
            let data = app.path().app_data_dir()?.join("workspace");
            std::fs::create_dir_all(&data)?;
            app.manage(Mutex::new(Workspaces::new(history)?));
            #[cfg(target_os = "macos")]
            macos::install(app.handle())?;
            open_window(app.handle(), &data)?;
            let paths = app.state::<Mutex<LaunchFiles>>().lock().unwrap().ready();
            open_files(app.handle(), paths);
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
            } => workspaces(app).last_focused = Some(label),
            RunEvent::WindowEvent {
                label,
                event: WindowEvent::CloseRequested { api, .. },
                ..
            } => {
                api.prevent_close();
                closing::request(app, Some(&label), 0);
            }
            RunEvent::ExitRequested { api, code, .. }
                if !app.state::<closing::Guard>().approved() =>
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
    fn cold_start_files_wait_for_window_and_selected_dataset() {
        let mut launch = LaunchFiles::default();
        let file = PathBuf::from("ontology.owl");
        assert!(launch.receive(vec![file.clone()]).is_none());
        let mut view = workspace::View {
            path: PathBuf::new(),
            dataset: None,
            pending: launch.ready(),
            zoom: 100,
        };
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

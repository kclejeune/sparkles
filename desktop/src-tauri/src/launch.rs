//! The single-instance callback wakes the private launch channel. File
//! associations stay on the separate document-open path.
use crate::{open_request, open_titled, report, server, workspaces};
use anyhow::{Context, Result};
use axum::{
    Extension, Json, Router,
    http::StatusCode,
    routing::{get, post},
};
use serde_json::{Value, json};
use sparkles_runtime::config::{
    instances::Environment,
    launch::{Choice, Launch, Target, ipc},
};
use tauri::{AppHandle, Manager};

pub fn handoff(app: &AppHandle, pending: ipc::Pending) -> Result<()> {
    let result = open_request(app, pending.request.clone());
    pending.finish(result.is_ok())?;
    result
}

pub fn request(app: &AppHandle, label: &str) -> Option<Launch> {
    workspaces(app).views.get(label)?.launch().cloned()
}

fn current(app: &AppHandle, window: &server::Window) -> Result<Launch, StatusCode> {
    let result = request(app, &window.label);
    window
        .while_current(|| result)
        .flatten()
        .ok_or(StatusCode::CONFLICT)
}

pub fn describe(choice: &Choice) -> Value {
    // An explicit path has no configured environment, but it is always local.
    let (target, environment) = match &choice.target {
        Target::Remote(base) => (format!("{base}/ui/"), choice.environment),
        Target::Catalog(_) => ("Local workspace".into(), Some(Environment::Local)),
        Target::Store(_) => ("Local store".into(), Some(Environment::Local)),
    };
    json!({"id":choice.name,"name":choice.name,"environment":environment,"uiBase":target})
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Select {
    id: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Exposure {
    enabled: bool,
}

pub fn exposure(app: &AppHandle, label: &str, enabled: bool) -> Result<()> {
    use tauri_plugin_dialog::{DialogExt, MessageDialogButtons};
    let req = request(app, label).context("Window closed")?;
    let Target::Catalog(path) = &req.selected.target else {
        anyhow::bail!("Select an embedded workspace")
    };
    if enabled {
        let view = app.get_webview_window(label).context("Window closed")?;
        let message = format!(
            "Allow local commands running as your account to read and write all datasets in {} using @desktop/{}? Sharing ends on revocation, last close or after 24 hours.",
            path.display(),
            req.selected.name
        );
        anyhow::ensure!(
            app.dialog()
                .message(message)
                .parent(&view)
                .title("Share Workspace with CLI")
                .buttons(MessageDialogButtons::OkCancel)
                .blocking_show(),
            "Sharing cancelled"
        );
    }
    // Window labels are never reused. The registry rechecks both membership
    // and the selected canonical directory after the native dialog.
    workspaces(app).exposure(label, enabled)
}

pub fn routes(app: AppHandle, routes: Router) -> Router {
    let sharing = app.clone();
    let expose = post(
        move |Extension(window): Extension<server::Window>, Json(change): Json<Exposure>| async move {
            if current(&sharing, &window).is_err() {
                return StatusCode::CONFLICT;
            }
            tauri::async_runtime::spawn_blocking(move || {
                match exposure(&sharing, &window.label, change.enabled) {
                    Ok(()) => StatusCode::NO_CONTENT,
                    Err(_) => StatusCode::FORBIDDEN,
                }
            })
            .await
            .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
        },
    );
    let read = app.clone();
    let list = get(
        move |Extension(window): Extension<server::Window>| async move {
            let req = current(&read, &window)?;
            let peers = req
                .choices
                .values()
                .filter(|choice| choice.target != req.selected.target)
                .map(describe)
                .collect::<Vec<_>>();
            let reset = tauri::async_runtime::spawn_blocking(move || {
                crate::reset::eligible(&read, &window)
            })
            .await
            .unwrap_or(false);
            let list = json!({"current": describe(&req.selected), "peers": peers,"reset":reset});
            Ok::<_, StatusCode>(([("cache-control", "no-store")], Json(list)))
        },
    );
    let select = post(
        move |Extension(window): Extension<server::Window>, Json(select): Json<Select>| async move {
            tauri::async_runtime::spawn_blocking(move || connect(&app, window, select))
                .await
                .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
        },
    );
    routes
        .route(server::EXPOSURE, expose)
        .route(server::INSTANCES, list)
        .route(server::CONNECT, select)
}

fn connect(app: &AppHandle, window: server::Window, select: Select) -> StatusCode {
    let Ok(mut request) = current(app, &window) else {
        return StatusCode::CONFLICT;
    };
    let Some(choice) = request.choices.get(&select.id) else {
        return StatusCode::NOT_FOUND;
    };
    request.selected = choice.clone();
    let Some(view) = app.get_webview_window(&window.label) else {
        return StatusCode::CONFLICT;
    };
    if !crate::closing::allow_switch(&view) || window.while_current(|| ()).is_none() {
        return StatusCode::CONFLICT;
    }
    match open_request(app, request) {
        Ok(()) => StatusCode::NO_CONTENT,
        Err(error) => {
            report(app, Err(error));
            StatusCode::CONFLICT
        }
    }
}

pub fn sign_in(app: &AppHandle, label: &str) -> Result<()> {
    // One lock covers both reads, so a closing window cannot drop the title.
    let (request, title) = workspaces(app)
        .views
        .get(label)
        .and_then(|view| Some((view.launch()?.clone(), view.title.clone())))
        .context("No active instance")?;
    let Target::Remote(base) = &request.selected.target else {
        anyhow::bail!("Select a remote instance to sign in")
    };
    // No WebView or shell JS handles a token or an authorization callback.
    sparkles_runtime::remote::client::login(
        base,
        true,
        false,
        Some("Sparkles Desktop"),
        None,
        false,
        false,
    )?;
    open_titled(app, request, None, title)
}

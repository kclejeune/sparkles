use crate::{active, imports, open_window, report, server, workspace::WindowRequest, workspaces};
use anyhow::Result;
use tauri::{
    AppHandle,
    menu::{MenuBuilder, MenuItem, SubmenuBuilder},
};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_opener::OpenerExt;

pub fn refresh(app: &AppHandle) -> Result<()> {
    let recent = workspaces(app).recent().to_vec();
    let mut history = SubmenuBuilder::new(app, "Recent Workspaces");
    for (i, path) in recent.iter().enumerate() {
        history = history.text(
            format!("recent-{i}"),
            path.to_string_lossy().replace('&', "&&"),
        );
    }
    let item = |id: &str, title: &str, shortcut: &str| {
        MenuItem::with_id(app, id, title, true, Some(shortcut))
    };
    let file = SubmenuBuilder::new(app, "File")
        .item(&item("new", "New Window", "CmdOrCtrl+N")?)
        .item(&item(
            "folder",
            "Open Data Directory…",
            "CmdOrCtrl+Shift+O",
        )?)
        .item(&history.build()?)
        .text("share", "Share Workspace with CLI…")
        .text("unshare", "Revoke CLI Access")
        .text("signin", "Sign In to Remote Instance…")
        .item(&item(
            "import",
            "Open RDF or Ontology File…",
            "CmdOrCtrl+O",
        )?)
        .separator()
        .item(&item("close", "Close Window", "CmdOrCtrl+W")?);
    #[cfg(not(target_os = "macos"))]
    let file = file.item(&item("quit", "Quit", "CmdOrCtrl+Q")?);
    let edit = SubmenuBuilder::new(app, "Edit")
        .undo()
        .redo()
        .separator()
        .cut()
        .copy()
        .paste()
        .select_all()
        .build()?;
    let view = SubmenuBuilder::new(app, "View")
        .item(&item("reload", "Reload", "CmdOrCtrl+R")?)
        .separator()
        .item(&item("in", "Zoom In", "CmdOrCtrl+=")?)
        .item(&item("out", "Zoom Out", "CmdOrCtrl+-")?)
        .item(&item("reset", "Actual Size", "CmdOrCtrl+0")?)
        .separator()
        .item(&item(
            "tools",
            "Toggle Developer Tools",
            "CmdOrCtrl+Shift+I",
        )?)
        .build()?;
    let help = SubmenuBuilder::new(app, "Help").text("docs", "Sparkles Documentation");
    use crate::updates::Menu;
    let help = match crate::updates::options(app) {
        Menu::Hidden => help,
        Menu::Notice(command) => help.item(&MenuItem::with_id(
            app,
            "upgrade-command",
            command,
            false,
            None::<&str>,
        )?),
        Menu::Checks(false) => help.text("updates-on", "Enable Update Checks at Startup"),
        Menu::Checks(true) => help
            .text("updates-now", "Check for Updates…")
            .text("updates-off", "Disable Update Checks"),
    }
    .build()?;
    let menu = MenuBuilder::new(app);
    #[cfg(target_os = "macos")]
    let menu = menu.item(
        &SubmenuBuilder::new(app, "Sparkles")
            .about(None)
            .separator()
            .services()
            .separator()
            .hide()
            .hide_others()
            .show_all()
            .separator()
            .item(&item("quit", "Quit Sparkles", "CmdOrCtrl+Q")?)
            .build()?,
    );
    app.set_menu(
        menu.item(&file.build()?)
            .item(&edit)
            .item(&view)
            .item(&help)
            .build()?,
    )?;
    Ok(())
}

// WebView2 must create additional windows off the synchronous menu callback.
// Opening a large catalog can also involve WAL replay.
fn open(app: &AppHandle, path: std::path::PathBuf) -> Result<()> {
    let app = app.clone();
    std::thread::Builder::new()
        .name("sparkles-open".into())
        .stack_size(sparkles_runtime::THREAD_STACK)
        .spawn(move || report(&app, open_window(&app, &path)))?;
    Ok(())
}

/// The extensions of the import picker's filter. GTK matches them as case-sensitive globs,
/// so on Linux each letter becomes a class such as `[gG]` and `example.TrIG.GZ` is offered.
/// The pickers of macOS and Windows ignore case and take plain extensions.
fn picker_patterns() -> Vec<String> {
    let extensions = server::picker_extensions().into_iter();
    if cfg!(target_os = "linux") {
        extensions.map(any_case).collect()
    } else {
        extensions.map(Into::into).collect()
    }
}

fn any_case(extension: &str) -> String {
    extension
        .chars()
        .map(|c| match c.to_ascii_uppercase() {
            upper if upper != c => format!("[{c}{upper}]"),
            _ => c.to_string(),
        })
        .collect()
}

pub fn handle(app: &AppHandle, id: &str) -> Result<()> {
    match id {
        "quit" => crate::closing::request(app, None, 0),
        "updates-on" | "updates-off" => crate::updates::set_enabled(app, id == "updates-on")?,
        "updates-now" => crate::updates::check(app, true),
        "docs" => app
            .opener()
            .open_url("https://sparkles.kclj.io/", None::<&str>)?,
        "folder" => {
            let handle = app.clone();
            app.dialog()
                .file()
                .set_title("Open Sparkles Data Directory")
                .pick_folder(move |choice| {
                    if let Some(path) = choice {
                        report(
                            &handle,
                            path.into_path()
                                .map_err(Into::into)
                                .and_then(|p| open(&handle, p)),
                        );
                    }
                });
        }
        _ if id.starts_with("recent-") => {
            let path = workspaces(app)
                .recent()
                .get(id[7..].parse::<usize>()?)
                .cloned();
            if let Some(path) = path {
                open(app, path)?;
            }
        }
        _ => {
            let Some(window) = active(app) else {
                return Ok(());
            };
            match id {
                "new" => {
                    let request = workspaces(app)
                        .views
                        .get(window.label())
                        .and_then(|view| Some((view.request.clone()?, view.title.clone())));
                    if let Some((request, title)) = request {
                        let handle = app.clone();
                        tauri::async_runtime::spawn_blocking(move || {
                            let result = match request {
                                WindowRequest::Launch(req, history) => {
                                    crate::open_titled(&handle, req, history, title)
                                }
                                WindowRequest::Shared { owner, dataset } => {
                                    crate::open_shared(&handle, owner, dataset)
                                }
                            };
                            report(&handle, result)
                        });
                    }
                }
                "share" | "unshare" => {
                    let handle = app.clone();
                    let enabled = id == "share";
                    tauri::async_runtime::spawn_blocking(move || {
                        report(
                            &handle,
                            crate::launch::exposure(&handle, window.label(), enabled),
                        )
                    });
                }
                "signin" => {
                    let handle = app.clone();
                    tauri::async_runtime::spawn_blocking(move || {
                        report(&handle, crate::launch::sign_in(&handle, window.label()))
                    });
                }
                "import" => {
                    let patterns = picker_patterns();
                    let patterns: Vec<_> = patterns.iter().map(String::as_str).collect();
                    app.dialog()
                        .file()
                        .set_title("Open RDF or Ontology File")
                        .add_filter("RDF and OWL", &patterns)
                        .pick_files(move |files| {
                            if let Some(files) = files {
                                let paths = files
                                    .into_iter()
                                    .filter_map(|f| f.into_path().ok())
                                    .collect();
                                imports(&window, paths);
                            }
                        });
                }
                "close" => window.close()?,
                "reload" => window.reload()?,
                "tools" if window.is_devtools_open() => window.close_devtools(),
                "tools" => window.open_devtools(),
                "in" | "out" | "reset" => {
                    let zoom = {
                        let mut work = workspaces(app);
                        let Some(view) = work.views.get_mut(window.label()) else {
                            return Ok(());
                        };
                        view.zoom = match id {
                            "in" => (view.zoom + 10).min(200),
                            "out" => (view.zoom - 10).max(50),
                            _ => 100,
                        };
                        view.zoom
                    };
                    window.set_zoom(f64::from(zoom) / 100.)?;
                }
                _ => {}
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picker_filter_ignores_case() {
        assert_eq!(any_case("gz"), "[gG][zZ]");
        assert_eq!(any_case("bz2"), "[bB][zZ]2");
        assert_eq!(any_case("n3"), "[nN]3");

        let patterns = picker_patterns();
        let extensions = server::picker_extensions();
        assert_eq!(patterns.len(), extensions.len());
        for (pattern, extension) in patterns.iter().zip(extensions) {
            if cfg!(target_os = "linux") {
                assert_eq!(*pattern, any_case(extension));
            } else {
                assert_eq!(pattern, extension);
            }
        }
    }
}

//! Tauri can destroy a WebView without running the browser's beforeunload prompt.
//! Ask each affected workbench for the same dirty marker as Browse's unsaved().
use crate::report;
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};
use tauri::{AppHandle, Manager, WebviewWindow};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons};

#[derive(Default)]
pub struct Guard {
    checking: AtomicBool,
    approved: AtomicBool,
}

impl Guard {
    pub fn approved(&self) -> bool {
        self.approved.load(Ordering::Acquire)
    }
}

// An unresponsive window needs confirmation too. Only an explicit false is safe.
fn needs_confirmation(window: &WebviewWindow) -> bool {
    let (tx, rx) = mpsc::channel();
    if window
        .eval_with_callback(
            r#"!!document.querySelector('[data-edit-form][data-dirty="true"]')"#,
            move |result| {
                let _ = tx.send(result);
            },
        )
        .is_err()
    {
        return true;
    }
    !matches!(rx.recv_timeout(Duration::from_secs(2)), Ok(value) if value == "false")
}

pub fn request(app: &AppHandle, label: Option<&str>, code: i32) {
    let guard = app.state::<Guard>();
    if guard.approved() || guard.checking.swap(true, Ordering::AcqRel) {
        return;
    }
    let windows = app
        .webview_windows()
        .into_values()
        .filter(|window| label.is_none_or(|id| window.label() == id))
        .collect::<Vec<_>>();
    let quit = label.is_none();
    let app = app.clone();
    // The event loop must stay free to service eval callbacks and native dialogs.
    tauri::async_runtime::spawn_blocking(move || {
        let guard = app.state::<Guard>();
        if let Some(window) = windows.iter().find(|window| needs_confirmation(window)) {
            let _ = window.set_focus();
            let message = if quit {
                "Quit Sparkles and discard unpreviewed edits in all windows?"
            } else {
                "Close this window and discard unpreviewed edits?"
            };
            if !app
                .dialog()
                .message(message)
                .title("Sparkles")
                .parent(window)
                .buttons(MessageDialogButtons::OkCancel)
                .blocking_show()
            {
                guard.checking.store(false, Ordering::Release);
                return;
            }
        }
        if quit {
            guard.approved.store(true, Ordering::Release);
            app.exit(code);
        } else {
            if let Some(window) = windows.first() {
                report(&app, window.destroy().map_err(Into::into));
            }
            guard.checking.store(false, Ordering::Release);
        }
    });
}

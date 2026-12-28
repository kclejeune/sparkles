//! Tauri can destroy a WebView without running the browser's beforeunload prompt.
//! Check the navigation guards in every affected workbench.
use crate::{report, workspace::Shutdown, workspaces};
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

    pub fn finish_shutdown(
        &self,
        shutdown: Shutdown,
        overdue: impl FnOnce(),
    ) -> anyhow::Result<()> {
        // Errors are reported only after *all* catalog locks have been released.
        let result = shutdown.wait(overdue);
        self.approved.store(true, Ordering::Release);
        result
    }
}

// A mapping run takes priority when quitting several windows. The prompt
// covers unsaved edits in all windows as well as the run that can still commit.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
enum GuardState {
    Clean,
    Edits,
    Unknown,
    Run,
}

fn inspect(window: &WebviewWindow) -> GuardState {
    let (tx, rx) = mpsc::channel();
    if window
        .eval_with_callback(include_str!("close-guard.js"), move |result| {
            let _ = tx.send(result);
        })
        .is_err()
    {
        return GuardState::Unknown;
    }
    rx.recv_timeout(Duration::from_secs(2))
        .ok()
        .and_then(|value| serde_json::from_str(&value).ok())
        .unwrap_or(GuardState::Unknown)
}

fn confirm<T>(
    windows: impl Iterator<Item = (T, GuardState)>,
    quit: bool,
    ask: impl FnOnce(T, &str) -> bool,
) -> bool {
    let Some((window, state)) = windows.max_by_key(|(_, state)| *state) else {
        return true;
    };
    let action = if quit {
        "Quit Sparkles and discard unsaved changes in all windows?"
    } else {
        "Close this window and discard unsaved changes?"
    };
    match state {
        GuardState::Clean => true,
        GuardState::Edits => ask(window, action),
        GuardState::Run => ask(
            window,
            &format!("{action} A mapping run is in progress and may still commit."),
        ),
        GuardState::Unknown => ask(
            window,
            &format!("Could not check for pending work. {action}"),
        ),
    }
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
        let states = windows.iter().map(|window| (window, inspect(window)));
        if !confirm(states, quit, |window, message| {
            let _ = window.set_focus();
            app.dialog()
                .message(message)
                .title("Sparkles")
                .parent(window)
                .buttons(MessageDialogButtons::OkCancel)
                .blocking_show()
        }) {
            guard.checking.store(false, Ordering::Release);
            return;
        }
        if !quit {
            // Destroying the last window can immediately trigger ExitRequested.
            // Allow that event to start the final drain even with no windows.
            guard.checking.store(false, Ordering::Release);
            if let Some(window) = windows.first() {
                report(&app, window.destroy().map_err(Into::into));
            }
            return;
        }

        let shutdown = workspaces(&app).begin_shutdown();
        for window in windows {
            let _ = window.set_enabled(false);
            let _ = window.set_title("Sparkles — Closing workspaces…");
        }
        if let Err(e) = guard.finish_shutdown(shutdown, || {
            app.dialog()
                .message("Sparkles is still closing workspaces and will quit automatically when they finish.")
                .title("Closing Sparkles")
                .show(|_| {});
        }) {
            eprintln!("Sparkles shutdown: {e:#}");
        }
        app.exit(code);
    });
}

#[cfg(test)]
mod tests {
    use super::{GuardState::*, confirm};

    #[test]
    fn close_obeys_confirmation_and_only_skips_it_for_clean_editors() {
        for state in [Edits, Run, Unknown] {
            for answer in [false, true] {
                let allowed = confirm([(0, state)].into_iter(), false, |_, message| {
                    assert!(message.contains("Close this window"));
                    assert_eq!(message.contains("may still commit"), state == Run);
                    answer
                });
                assert_eq!(allowed, answer);
            }
        }
        assert!(confirm([(0, Clean)].into_iter(), false, |_, _| panic!()));
    }

    #[test]
    fn quit_checks_background_editors_and_warns_about_an_active_run() {
        for answer in [false, true] {
            let states = [Clean, Edits, Run, Clean].into_iter().enumerate();
            let allowed = confirm(states, true, |index, message| {
                assert_eq!(index, 2);
                assert!(message.contains("all windows"));
                assert!(message.contains("may still commit"));
                answer
            });
            assert_eq!(allowed, answer);
        }
    }
}

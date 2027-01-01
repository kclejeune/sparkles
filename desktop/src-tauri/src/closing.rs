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

#[derive(Debug, PartialEq, Eq)]
pub enum Decision {
    Now,
    Cancel,
    Later,
}

impl Guard {
    pub fn release(&self) {
        self.checking.store(false, Ordering::Release);
    }

    pub fn approved(&self) -> bool {
        self.approved.load(Ordering::Acquire)
    }

    pub fn begin(&self) -> Decision {
        if self.approved() {
            Decision::Now
        } else if self.checking.swap(true, Ordering::AcqRel) {
            Decision::Cancel
        } else {
            Decision::Later
        }
    }

    pub fn resolve_quit(
        &self,
        shutdown: Option<Shutdown>,
        overdue: impl FnOnce(),
        before_exit: impl FnOnce() -> anyhow::Result<()>,
        reply: impl FnOnce(Option<&anyhow::Result<()>>),
    ) -> anyhow::Result<()> {
        let Some(shutdown) = shutdown else {
            self.checking.store(false, Ordering::Release);
            reply(None);
            return Ok(());
        };
        // Errors are reported only after *all* catalog locks have been released.
        // Keep concurrent quits blocked until an installer has finished.
        let result = shutdown.wait(overdue).and_then(|()| before_exit());
        self.approved.store(true, Ordering::Release);
        reply(Some(&result));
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
    let handle = app.clone();
    request_with_reply(app, label, move |approved| {
        if approved {
            handle.exit(code);
        }
    });
}

/// Only Later promises an asynchronous quit reply. A concurrent request
/// cannot consume the reply owed to the original AppKit termination request.
pub fn request_with_reply(
    app: &AppHandle,
    label: Option<&str>,
    reply: impl FnOnce(bool) + Send + 'static,
) -> Decision {
    request_with_action(app, label, || Ok(()), move |result| reply(result.is_some()))
}

pub fn request_with_action(
    app: &AppHandle,
    label: Option<&str>,
    before_exit: impl FnOnce() -> anyhow::Result<()> + Send + 'static,
    reply: impl FnOnce(Option<&anyhow::Result<()>>) + Send + 'static,
) -> Decision {
    // Startup can still be waiting for a layout choice.
    if app
        .try_state::<std::sync::Mutex<crate::Workspaces>>()
        .is_none()
    {
        return Decision::Now;
    }
    let decision = app.state::<Guard>().begin();
    if decision != Decision::Later {
        return decision;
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
        let confirmed = confirm(states, quit, |window, message| {
            let _ = window.set_focus();
            app.dialog()
                .message(message)
                .title("Sparkles")
                .parent(window)
                .buttons(MessageDialogButtons::OkCancel)
                .blocking_show()
        });
        if !quit {
            // Destroying the last window can immediately trigger ExitRequested.
            // Allow that event to start the final drain even with no windows.
            guard.checking.store(false, Ordering::Release);
            if confirmed && let Some(window) = windows.first() {
                report(&app, window.destroy().map_err(Into::into));
            }
            return;
        }

        let shutdown = confirmed.then(|| {
            let shutdown = workspaces(&app).begin_shutdown();
            for window in windows {
                let _ = window.set_enabled(false);
                let _ = window.set_title("Sparkles — Closing workspaces…");
            }
            shutdown
        });
        if let Err(e) = guard.resolve_quit(shutdown, || {
            app.dialog()
                .message("Sparkles is still closing workspaces and will quit automatically when they finish.")
                .title("Closing Sparkles")
                .show(|_| {});
        }, before_exit, reply) {
            eprintln!("Sparkles shutdown: {e:#}");
        }
    });
    Decision::Later
}

pub fn allow_recovery(windows: &[WebviewWindow]) -> bool {
    windows.iter().all(|window| match inspect(window) {
        GuardState::Clean => true,
        GuardState::Edits => window
            .dialog()
            .message("Discard unsaved edits in this window and continue local recovery?")
            .parent(window)
            .buttons(MessageDialogButtons::OkCancel)
            .blocking_show(),
        GuardState::Run | GuardState::Unknown => false,
    })
}

pub fn allow_switch(window: &WebviewWindow) -> bool {
    match inspect(window) {
        GuardState::Clean => true,
        GuardState::Edits => window
            .dialog()
            .message("Open another instance in a new window and keep the current edits here?")
            .buttons(MessageDialogButtons::OkCancel)
            .blocking_show(),
        GuardState::Run | GuardState::Unknown => false,
    }
}

#[cfg(test)]
mod tests {
    use super::{Decision, Guard, GuardState::*, confirm};

    #[test]
    fn deferred_quit_cancellation_replies_once_and_allows_a_retry() {
        let guard = Guard::default();
        let mut replies = vec![];
        assert_eq!(guard.begin(), Decision::Later);
        assert_eq!(guard.begin(), Decision::Cancel);
        guard
            .resolve_quit(
                None,
                || panic!(),
                || panic!(),
                |answer| replies.push(answer.is_some()),
            )
            .unwrap();
        assert_eq!(replies, [false]);
        assert!(!guard.approved());
        assert_eq!(guard.begin(), Decision::Later);
    }

    #[test]
    fn installer_runs_after_drain_and_before_exit_is_allowed() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let mut work = crate::Workspaces::new(root.path().join("recent.json"))?;
        let guard = Guard::default();
        assert_eq!(guard.begin(), Decision::Later);
        let mut installed = false;
        guard.resolve_quit(
            Some(work.begin_shutdown()),
            || panic!(),
            || {
                assert_eq!(guard.begin(), Decision::Cancel);
                installed = true;
                Ok(())
            },
            |result| {
                assert!(result.unwrap().is_ok());
                assert!(guard.approved());
            },
        )?;
        assert!(installed);
        Ok(())
    }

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

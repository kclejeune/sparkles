//! Dock Quit can reach Tao's applicationWillTerminate: without ExitRequested.
//! Defer AppKit termination while the normal workbench quit checks run.
use crate::closing::{Decision, request_with_reply};
use anyhow::{Context, Result, ensure};
use dispatch2::DispatchQueue;
use objc2::{
    MainThreadMarker, ffi,
    runtime::{AnyObject, AnyProtocol, Bool, Imp, Sel},
    sel,
};
use objc2_app_kit::{NSApplication, NSApplicationTerminateReply as Reply};
use tauri::AppHandle;

static APP: std::sync::OnceLock<AppHandle> = std::sync::OnceLock::new();

fn reply(approved: bool) {
    // Enqueue even an immediate result so AppKit first receives NSTerminateLater.
    DispatchQueue::main().exec_async(move || {
        let mtm = MainThreadMarker::new().expect("AppKit main queue");
        NSApplication::sharedApplication(mtm).replyToApplicationShouldTerminate(approved);
    });
}

extern "C-unwind" fn should_terminate(_: &AnyObject, _: Sel, _: &NSApplication) -> Reply {
    std::panic::catch_unwind(|| {
        let Some(app) = APP.get() else {
            return Reply::TerminateCancel;
        };
        match request_with_reply(app, None, reply) {
            Decision::Now => Reply::TerminateNow,
            Decision::Cancel => Reply::TerminateCancel,
            Decision::Later => Reply::TerminateLater,
        }
    })
    .unwrap_or(Reply::TerminateCancel)
}

pub fn install(app: &AppHandle) -> Result<()> {
    let mtm = MainThreadMarker::new().context("Install the quit handler on the main thread")?;
    let application = NSApplication::sharedApplication(mtm);
    let delegate = application.delegate().context("Missing Tao delegate")?;
    let object: &AnyObject = (*delegate).as_ref();
    let class = object.class();
    let selector = sel!(applicationShouldTerminate:);
    ensure!(
        class.name() == c"TaoAppDelegateParent" && class.instance_method(selector).is_none(),
        "Unexpected application delegate or existing quit handler"
    );
    let protocol = AnyProtocol::get(c"NSApplicationDelegate").context("Missing AppKit protocol")?;
    // SAFETY: Query the optional instance method on AppKit's registered protocol.
    let method =
        unsafe { ffi::protocol_getMethodDescription(protocol, selector, Bool::NO, Bool::YES) };
    ensure!(
        !method.types.is_null(),
        "Missing AppKit quit method encoding"
    );
    // SAFETY: The callback matches applicationShouldTerminate: (self, _cmd,
    // NSApplication* -> NSApplicationTerminateReply). Objective-C erases the
    // function type to IMP. Only add this missing method to Tao's own class.
    type Handler = extern "C-unwind" fn(&AnyObject, Sel, &NSApplication) -> Reply;
    let installed = unsafe {
        ffi::class_addMethod(
            std::ptr::from_ref(class).cast_mut(),
            selector,
            std::mem::transmute::<Handler, Imp>(should_terminate),
            method.types,
        )
    };
    ensure!(
        installed.as_bool(),
        "Cannot install the AppKit quit handler"
    );
    ensure!(
        APP.set(app.clone()).is_ok(),
        "Duplicate AppKit quit handler"
    );
    // Refresh AppKit's cached optional selectors, retaining the same delegate
    // and all of Tao's state and existing notification handlers.
    application.setDelegate(None);
    application.setDelegate(Some(&delegate));
    Ok(())
}

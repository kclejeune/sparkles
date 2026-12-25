//! The C interface that `include/sparkles.h` declares: merge gates of an existing database.
//!
//! The functions run the same service operations as the gate handles of the other embedded
//! bindings, so results, codes and checks agree with them. The header documents the
//! contract. The tests below hold the two in step.
//!
//! Handles are boxes that C owns between the call that returns one and the call that frees
//! it. Every entry point goes through [`guard`] or [`contain`], so neither an error nor a
//! panic unwinds into C.

use crate::jni_calls::{discard_panic, panic_message};
use crate::{ErrorKind, FfiError, services};
use serde_json::{Value, json};
use sparkles::store::StoreOptions;
use sparkles::task::Control;
use sparkles::{Dataset, Error, Result};
use std::ffi::{CStr, CString, c_char};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

/// `SPARKLES_C_ABI_VERSION`: raised by a change that breaks a compiled caller.
const C_ABI_VERSION: u32 = 1;

const OPEN_READ_ONLY: u32 = 1;

const OK: i32 = 0;
const PANIC: i32 = 13;

/// The `sparkles_status` of an engine error. Values are part of the ABI and never reused.
fn status(kind: ErrorKind) -> i32 {
    match kind {
        ErrorKind::Invalid
        | ErrorKind::Malformed
        | ErrorKind::SparqlSyntax
        | ErrorKind::RdfParse => 1,
        ErrorKind::NotFound | ErrorKind::HistoryGone => 2,
        ErrorKind::NotPermitted => 3,
        ErrorKind::Conflict => 4,
        ErrorKind::PreconditionFailed => 5,
        ErrorKind::Rejected | ErrorKind::GuardMissing => 6,
        ErrorKind::Unsupported | ErrorKind::HistoryUnsupported => 7,
        ErrorKind::Timeout => 8,
        ErrorKind::Cancelled => 9,
        ErrorKind::BudgetExceeded => 10,
        ErrorKind::Locked | ErrorKind::WriterBusy => 11,
        ErrorKind::Io | ErrorKind::StorageFull => 12,
        ErrorKind::Service
        | ErrorKind::Corrupt
        | ErrorKind::Poisoned
        | ErrorKind::TransactionEnded
        | ErrorKind::Backup
        | ErrorKind::Other => 14,
    }
}

/// `sparkles_dataset`.
pub struct CDataset {
    ds: Dataset,
    read_only: bool,
}

/// `sparkles_operation`.
pub struct COperation(Control);

/// `sparkles_error`.
pub struct CError {
    status: i32,
    code: CString,
    message: CString,
    details: Option<CString>,
}

/// Text for C, which ends at its first NUL: any inside becomes U+FFFD.
fn c_text(s: &str) -> CString {
    CString::new(s.replace('\0', "\u{fffd}")).unwrap_or_default()
}

impl CError {
    fn new(status: i32, code: &str, message: &str) -> CError {
        CError {
            status,
            code: c_text(code),
            message: c_text(message),
            details: None,
        }
    }
}

impl From<Error> for CError {
    fn from(e: Error) -> CError {
        let details = match &e {
            Error::GateFailed(v) => Some(c_text(&json!({ "gate": v.to_json() }).to_string())),
            _ => None,
        };
        let (code, message) = (e.code().to_string(), e.to_string());
        CError {
            details,
            ..CError::new(status(FfiError::from(e).kind()), &code, &message)
        }
    }
}

/// Run `f` and hand its value to `out` or its error to `error`, and return the status. Both
/// parameters are cleared first, and a null `out` is refused before `f` runs, so that no
/// write happens whose result is lost. An error is turned into C's form inside the panic
/// boundary, since its text can come from code that panics.
///
/// # Safety
/// `out` and `error` are each null or valid for a write of a pointer.
unsafe fn guard<T>(
    out: *mut *mut T,
    error: *mut *mut CError,
    f: impl FnOnce() -> Result<*mut T>,
) -> i32 {
    // SAFETY: the caller guarantees that a non-null parameter is valid for the write.
    unsafe {
        if !out.is_null() {
            out.write(null_mut());
        }
        if !error.is_null() {
            error.write(null_mut());
        }
    }
    let checked = || {
        if out.is_null() {
            return Err(Error::invalid("the output parameter is null"));
        }
        f()
    };
    let failure = match catch_unwind(AssertUnwindSafe(|| checked().map_err(CError::from))) {
        Ok(Ok(value)) => {
            // SAFETY: `checked` refused a null `out`, and the caller guarantees that any
            // other is valid.
            unsafe { out.write(value) };
            return OK;
        }
        Ok(Err(failure)) => failure,
        Err(panic) => {
            let message = panic_message(panic.as_ref());
            discard_panic(panic);
            CError::new(PANIC, "panic", &message)
        }
    };
    let status = failure.status;
    if !error.is_null() {
        // SAFETY: `error` is not null, and the caller guarantees it is then valid.
        unsafe { error.write(Box::into_raw(Box::new(failure))) };
    }
    status
}

/// Make a handle outside [`guard`], for a function without an error parameter. A panic
/// gives null.
fn create<T>(f: impl FnOnce() -> T) -> *mut T {
    match catch_unwind(AssertUnwindSafe(|| Box::into_raw(Box::new(f())))) {
        Ok(handle) => handle,
        Err(panic) => {
            discard_panic(panic);
            null_mut()
        }
    }
}

/// Run a call that reports nothing, such as a free, without letting a panic reach C.
fn contain(f: impl FnOnce()) {
    if let Err(panic) = catch_unwind(AssertUnwindSafe(f)) {
        discard_panic(panic);
    }
}

/// A text argument, borrowed.
///
/// # Safety
/// `p` is null or a NUL-terminated string that lives and stays unchanged for `'a`.
unsafe fn text<'a>(p: *const c_char, what: &str) -> Result<&'a str> {
    if p.is_null() {
        return Err(Error::invalid(format!("{what} is null")));
    }
    // SAFETY: `p` is not null, and the caller guarantees the string and its lifetime.
    unsafe { CStr::from_ptr(p) }
        .to_str()
        .map_err(|e| Error::invalid(format!("{what} is not UTF-8: {e}")))
}

/// Run a gate operation and return its result as a JSON string that C owns.
///
/// # Safety
/// `dataset` and `operation` are each null or a live handle for the duration of the call.
unsafe fn run(
    dataset: *const CDataset,
    operation: *const COperation,
    op: &str,
    arguments: &Value,
) -> Result<*mut c_char> {
    // SAFETY: the caller guarantees that a non-null handle is live.
    let dataset = unsafe { dataset.as_ref() }.ok_or_else(|| Error::invalid("dataset is null"))?;
    // SAFETY: as above.
    let control = unsafe { operation.as_ref() }.map_or_else(Control::none, |o| o.0.clone());
    if dataset.read_only && services::writes(op) {
        return Err(Error::NotPermitted(
            "the dataset was opened read-only".into(),
        ));
    }
    let result = services::run(&dataset.ds, op, arguments, &control)?;
    // JSON escapes a NUL, so none is replaced here
    Ok(c_text(&result.to_string()).into_raw())
}

/// The version of the C interface.
// SAFETY: a unique symbol name with the library's prefix.
#[unsafe(no_mangle)]
pub extern "C" fn sparkles_abi_version() -> u32 {
    C_ABI_VERSION
}

/// The status of an error, or `SPARKLES_OK` for null.
///
/// # Safety
/// `error` is null or a live error of this library.
// SAFETY: a unique symbol name with the library's prefix.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sparkles_error_status(error: *const CError) -> i32 {
    // SAFETY: the caller guarantees that a non-null error is live.
    unsafe { error.as_ref() }.map_or(OK, |e| e.status)
}

/// The stable code of an error, which lives as long as the error.
///
/// # Safety
/// `error` is null or a live error of this library.
// SAFETY: a unique symbol name with the library's prefix.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sparkles_error_code(error: *const CError) -> *const c_char {
    // SAFETY: the caller guarantees that a non-null error is live.
    unsafe { error.as_ref() }.map_or(null(), |e| e.code.as_ptr())
}

/// The message of an error, which lives as long as the error.
///
/// # Safety
/// `error` is null or a live error of this library.
// SAFETY: a unique symbol name with the library's prefix.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sparkles_error_message(error: *const CError) -> *const c_char {
    // SAFETY: the caller guarantees that a non-null error is live.
    unsafe { error.as_ref() }.map_or(null(), |e| e.message.as_ptr())
}

/// The JSON details of an error, or null. They live as long as the error.
///
/// # Safety
/// `error` is null or a live error of this library.
// SAFETY: a unique symbol name with the library's prefix.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sparkles_error_details(error: *const CError) -> *const c_char {
    // SAFETY: the caller guarantees that a non-null error is live.
    unsafe { error.as_ref() }
        .and_then(|e| e.details.as_ref())
        .map_or(null(), |d| d.as_ptr())
}

/// Free an error.
///
/// # Safety
/// `error` is null or an error of this library that was not freed.
// SAFETY: a unique symbol name with the library's prefix.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sparkles_error_free(error: *mut CError) {
    if !error.is_null() {
        // SAFETY: the error came from `Box::into_raw` and the caller gives it up once.
        contain(|| drop(unsafe { Box::from_raw(error) }));
    }
}

/// Free a string that an output parameter received.
///
/// # Safety
/// `string` is null or a string of this library that was neither freed nor written to. Its
/// length is read again here, so a NUL written into it would free the wrong size.
// SAFETY: a unique symbol name with the library's prefix.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sparkles_string_free(string: *const c_char) {
    if !string.is_null() {
        // SAFETY: the string came from `CString::into_raw` and the caller gives it up once.
        contain(|| drop(unsafe { CString::from_raw(string.cast_mut()) }));
    }
}

/// A handle that cancels calls and bounds their time from now on, or null if the library
/// fails to make one.
// SAFETY: a unique symbol name with the library's prefix.
#[unsafe(no_mangle)]
pub extern "C" fn sparkles_operation_new(timeout_ms: u64) -> *mut COperation {
    create(|| {
        let deadline = (timeout_ms != 0)
            .then(|| Instant::now().checked_add(Duration::from_millis(timeout_ms)))
            .flatten();
        COperation(Control {
            deadline,
            ..Control::none()
        })
    })
}

/// Stop the calls that use the operation.
///
/// # Safety
/// `operation` is null or a live operation of this library.
// SAFETY: a unique symbol name with the library's prefix.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sparkles_operation_cancel(operation: *const COperation) {
    // SAFETY: the caller guarantees that a non-null operation is live.
    if let Some(o) = unsafe { operation.as_ref() } {
        contain(|| o.0.cancel.cancel());
    }
}

/// Free an operation.
///
/// # Safety
/// `operation` is null or an operation of this library that was not freed and that no call
/// uses.
// SAFETY: a unique symbol name with the library's prefix.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sparkles_operation_free(operation: *mut COperation) {
    if !operation.is_null() {
        // SAFETY: it came from `Box::into_raw` and the caller gives it up once.
        contain(|| drop(unsafe { Box::from_raw(operation) }));
    }
}

/// Open an existing database directory.
///
/// # Safety
/// `path` is null or a NUL-terminated string, and `dataset` and `error` are each null or
/// valid for a write of a pointer.
// SAFETY: a unique symbol name with the library's prefix.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sparkles_dataset_open(
    path: *const c_char,
    flags: u32,
    dataset: *mut *mut CDataset,
    error: *mut *mut CError,
) -> i32 {
    // SAFETY: the caller guarantees the parameters as `guard` and `text` need them.
    unsafe {
        guard(dataset, error, || {
            let path = text(path, "path")?;
            if flags & !OPEN_READ_ONLY != 0 {
                return Err(Error::invalid(format!("unknown open flags: {flags:#x}")));
            }
            let ds = Dataset::open_existing_with(path, StoreOptions::default())?;
            Ok(Box::into_raw(Box::new(CDataset {
                ds,
                read_only: flags & OPEN_READ_ONLY != 0,
            })))
        })
    }
}

/// Close a dataset.
///
/// # Safety
/// `dataset` is null or a dataset of this library that was not closed and that no call
/// uses.
// SAFETY: a unique symbol name with the library's prefix.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sparkles_dataset_close(dataset: *mut CDataset) {
    if !dataset.is_null() {
        // SAFETY: it came from `Box::into_raw` and the caller gives it up once.
        contain(|| drop(unsafe { Box::from_raw(dataset) }));
    }
}

/// The suites that merges into a branch must pass.
///
/// # Safety
/// Handles are null or live, `branch` is null or a NUL-terminated string, and `json` and
/// `error` are each null or valid for a write of a pointer.
// SAFETY: a unique symbol name with the library's prefix.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sparkles_gate_get(
    dataset: *const CDataset,
    branch: *const c_char,
    operation: *const COperation,
    json: *mut *const c_char,
    error: *mut *mut CError,
) -> i32 {
    // SAFETY: the caller guarantees the parameters as `guard`, `text` and `run` need them.
    unsafe {
        guard(json.cast::<*mut c_char>(), error, || {
            let arguments = json!({ "branch": text(branch, "branch")? });
            run(dataset, operation, "gate.get", &arguments)
        })
    }
}

/// Require suites on merges into a protected branch.
///
/// # Safety
/// Handles are null or live, `branch` is null or a NUL-terminated string, `suites` is null
/// or points to `count` pointers that are each null or a NUL-terminated string, and `json`
/// and `error` are each null or valid for a write of a pointer.
// SAFETY: a unique symbol name with the library's prefix.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sparkles_gate_set(
    dataset: *const CDataset,
    branch: *const c_char,
    suites: *const *const c_char,
    count: usize,
    operation: *const COperation,
    json: *mut *const c_char,
    error: *mut *mut CError,
) -> i32 {
    // SAFETY: the caller guarantees the parameters as `guard`, `text` and `run` need them.
    // The array is read only below the bound of required suites, so a count that no array
    // can have never forms a pointer.
    unsafe {
        guard(json.cast::<*mut c_char>(), error, || {
            let branch = text(branch, "branch")?;
            let max = sparkles::store::MAX_REQUIRED_SUITES;
            if count > max {
                return Err(Error::invalid(format!(
                    "a branch requires at most {max} gate suites, not {count}"
                )));
            }
            if suites.is_null() && count > 0 {
                return Err(Error::invalid("suites is null"));
            }
            let suites = (0..count)
                .map(|i| text(suites.add(i).read(), "a suite"))
                .collect::<Result<Vec<_>>>()?;
            let arguments = json!({ "branch": branch, "suites": suites });
            run(dataset, operation, "gate.set", &arguments)
        })
    }
}

/// The run records of the gated merges into a branch.
///
/// # Safety
/// Handles are null or live, `branch` is null or a NUL-terminated string, `after` is null
/// or valid for a read, and `json` and `error` are each null or valid for a write of a
/// pointer.
// SAFETY: a unique symbol name with the library's prefix.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sparkles_gate_runs(
    dataset: *const CDataset,
    branch: *const c_char,
    after: *const u64,
    limit: u32,
    operation: *const COperation,
    json: *mut *const c_char,
    error: *mut *mut CError,
) -> i32 {
    // SAFETY: the caller guarantees the parameters as `guard`, `text` and `run` need them.
    unsafe {
        guard(json.cast::<*mut c_char>(), error, || {
            let arguments = json!({
                "branch": text(branch, "branch")?,
                "after": after.as_ref(),
                "limit": (limit != 0).then_some(limit),
            });
            run(dataset, operation, "gate.runs", &arguments)
        })
    }
}

/// Merge although a required suite fails, and record the override.
///
/// # Safety
/// Handles are null or live, `request` is null or a NUL-terminated string, and `json` and
/// `error` are each null or valid for a write of a pointer.
// SAFETY: a unique symbol name with the library's prefix.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sparkles_gate_merge(
    dataset: *const CDataset,
    request: *const c_char,
    operation: *const COperation,
    json: *mut *const c_char,
    error: *mut *mut CError,
) -> i32 {
    // SAFETY: the caller guarantees the parameters as `guard`, `text` and `run` need them.
    unsafe {
        guard(json.cast::<*mut c_char>(), error, || {
            let request: Value = serde_json::from_str(text(request, "request")?)
                .map_err(|e| Error::invalid(format!("request: {e}")))?;
            if !request.is_object() {
                return Err(Error::invalid("request: a JSON object"));
            }
            run(dataset, operation, "gate.merge", &request)
        })
    }
}

#[cfg(test)]
mod tests;

//! Hand-written JNI entry points for the calls that small reads make most often (P04 §5.4).
//!
//! Every other call goes through UniFFI and JNA. These functions call the same Rust methods
//! as the UniFFI exports and pass the same bytes, so only the transport changes. They take
//! the handles that UniFFI gave the Kotlin objects and borrow the objects behind them. The
//! Kotlin side holds the object's UniFFI call counter for the duration of the call
//! (`uniffiBorrowHandle`, added to the generated classes by the `ffiBindings` task), so the
//! object cannot be freed while it is borrowed. Objects these functions create are handed
//! out as UniFFI handles, which the Kotlin side wraps in the generated classes, and freed
//! as UniFFI frees them.
//!
//! An error is thrown as `SparklesJniFailure` carrying the error in UniFFI's own
//! serialization, which the Kotlin side reads back with the generated converter, and a
//! panic is thrown as one carrying its message, which becomes UniFFI's
//! `InternalException`. Neither unwinds through the JVM.

use crate::error::{ErrorKind, FfiError, FfiResult};
use crate::query::{Execution, FfiQuery, QueryOpts, TimedExecution};
use crate::read::{DeliverResult, FfiCursor};
use crate::{FfiDataset, FfiReadTxn, UniFfiTag};
use jni_sys::{
    JNIEnv, JNINativeInterface__1_6, jboolean, jbyte, jbyteArray, jclass, jint, jlong, jlongArray,
    jsize, jvalue,
};
use std::any::Any;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::null_mut;
use std::sync::Arc;
use uniffi::{Handle, HandleAlloc, Lift, Lower};

/// Changes when an entry point's signature or serialized wire layout changes; the Kotlin side
/// checks it before turning these calls on.
const ABI_VERSION: jint = 5;

type Env = *mut JNIEnv;

/// What the failure's `kind` says its bytes hold.
const FAILURE_ERROR: jint = 0;
const FAILURE_PANIC: jint = 1;

/// The function table of the JVM's JNI 1.6 interface.
///
/// # Safety
/// `env` must be the environment the JVM passed to the current native call.
unsafe fn jni<'a>(env: Env) -> &'a JNINativeInterface__1_6 {
    unsafe { &(**env).v1_6 }
}

/// The object behind a handle that UniFFI made with `Arc::into_raw`, borrowed.
/// Refuses a zero handle so a null/uninitialized native handle never forms a null reference.
///
/// # Safety
/// If non-zero, `handle` must be one UniFFI made for a `T`, and the Kotlin object that owns
/// it must hold its call counter until the borrow ends.
unsafe fn borrow<'a, T>(handle: jlong) -> FfiResult<&'a T> {
    if handle == 0 {
        return Err(FfiError::new(ErrorKind::Invalid, "null native handle"));
    }
    Ok(unsafe { &*(handle as u64 as usize as *const T) })
}

/// A new object as a UniFFI handle, which the Kotlin side wraps in its generated class.
fn handle<T: HandleAlloc<UniFfiTag>>(value: Arc<T>) -> jlong {
    T::new_handle(value).as_raw() as jlong
}

/// Free an object that a handle owns, as UniFFI's `free` function does.
///
/// # Safety
/// The handle must be one UniFFI made for a `T`, and must not be used again.
unsafe fn free<T: HandleAlloc<UniFfiTag>>(handle: jlong) {
    if handle != 0 {
        drop(unsafe { T::consume_handle(Handle::from_raw_unchecked(handle as u64)) });
    }
}

/// The bytes of a Java `byte[]`, copied. A null array is refused, since JNI does not
/// define reading one, and so is a copy that left an exception pending, which then
/// reaches Java in place of this error. An entry point reads its arrays before it
/// borrows the object behind a handle.
unsafe fn read_bytes(env: Env, array: jbyteArray) -> FfiResult<Vec<u8>> {
    if array.is_null() {
        return Err(FfiError::new(ErrorKind::Malformed, "a null byte array"));
    }
    unsafe {
        let f = jni(env);
        let n = (f.GetArrayLength)(env, array).max(0) as usize;
        let mut v = Vec::<u8>::with_capacity(n);
        (f.GetByteArrayRegion)(env, array, 0, n as jsize, v.as_mut_ptr() as *mut jbyte);
        if (f.ExceptionCheck)(env) {
            return Err(FfiError::new(
                ErrorKind::Malformed,
                "a byte array could not be read",
            ));
        }
        v.set_len(n);
        Ok(v)
    }
}

/// OpenJDK/HotSpot's `ArraysSupport.SOFT_MAX_ARRAY_LENGTH` (`i32::MAX - 8`). Lengths
/// above this are permanently refused by HotSpot with `Requested array size exceeds VM
/// limit` regardless of heap size, so they are rejected before calling `NewByteArray`.
const MAX_JVM_BYTE_ARRAY_LEN: usize = (i32::MAX - 8) as usize;

fn checked_jni_len_with(len: usize, max: usize) -> FfiResult<jsize> {
    if len > max {
        return Err(FfiError::new(
            ErrorKind::Other,
            "result byte array exceeds JVM maximum length",
        ));
    }
    jsize::try_from(len).map_err(|_| {
        FfiError::new(
            ErrorKind::Other,
            "result byte array exceeds JVM maximum length",
        )
    })
}

/// A new Java `byte[]` with these bytes, or `Ok(null)` with an `OutOfMemoryError` pending
/// when the JVM allocation fails. Returns an error when `bytes.len()` exceeds `max_bytes`.
unsafe fn new_bytes_with_limit(env: Env, bytes: &[u8], max_bytes: usize) -> FfiResult<jbyteArray> {
    let n = checked_jni_len_with(bytes.len(), max_bytes)?;
    unsafe {
        let f = jni(env);
        let array = (f.NewByteArray)(env, n);
        if !array.is_null() {
            (f.SetByteArrayRegion)(env, array, 0, n, bytes.as_ptr() as *const jbyte);
        }
        Ok(array)
    }
}

/// A new Java `byte[]` with these bytes, or `Ok(null)` with an `OutOfMemoryError` pending
/// when the JVM allocation fails. Returns an error when `bytes.len() > MAX_JVM_BYTE_ARRAY_LEN`
/// so the caller throws a Java exception instead of returning a silent `null` or hitting
/// HotSpot's VM array-size limit.
unsafe fn new_bytes(env: Env, bytes: &[u8]) -> FfiResult<jbyteArray> {
    unsafe { new_bytes_with_limit(env, bytes, MAX_JVM_BYTE_ARRAY_LEN) }
}

/// Validate `out` is a non-null `long[]` of length at least 1 before mutating cursor state.
unsafe fn check_out(env: Env, out: jlongArray) -> FfiResult<()> {
    if out.is_null() {
        return Err(FfiError::new(ErrorKind::Malformed, "a null output array"));
    }
    unsafe {
        let f = jni(env);
        let len = (f.GetArrayLength)(env, out);
        if (f.ExceptionCheck)(env) {
            return Err(FfiError::new(
                ErrorKind::Malformed,
                "an output array could not be inspected",
            ));
        }
        if len < 1 {
            return Err(FfiError::new(
                ErrorKind::Malformed,
                "an output array must have length at least 1",
            ));
        }
        Ok(())
    }
}

/// Store `value` in `out[0]`, refusing null or empty arrays and surfacing JNI exceptions.
unsafe fn set_out(env: Env, out: jlongArray, value: jlong) -> FfiResult<()> {
    unsafe { check_out(env, out) }?;
    unsafe {
        let f = jni(env);
        (f.SetLongArrayRegion)(env, out, 0, 1, &value);
        if (f.ExceptionCheck)(env) {
            return Err(FfiError::new(
                ErrorKind::Malformed,
                "an output array could not be written",
            ));
        }
        Ok(())
    }
}

/// Bounded replacement payload matching `kind`'s wire format when the original failure
/// payload exceeds JNI's `i32::MAX` `byte[]` limit.
fn fallback_throw_payload(kind: jint) -> Vec<u8> {
    if kind == FAILURE_ERROR {
        let mut buf = Vec::new();
        <FfiError as Lower<UniFfiTag>>::write(
            FfiError::new(
                ErrorKind::Other,
                "JNI error payload exceeds JVM maximum byte array length",
            ),
            &mut buf,
        );
        buf
    } else {
        b"JNI panic payload exceeds JVM maximum byte array length".to_vec()
    }
}

/// Throw a `SparklesJniFailure` unless an exception is pending already.
unsafe fn throw(env: Env, kind: jint, payload: &[u8]) {
    unsafe {
        let f = jni(env);
        if (f.ExceptionCheck)(env) {
            return;
        }
        let class: jclass = (f.FindClass)(
            env,
            c"io/github/kclejeune/sparkles/jena/internal/ffi/SparklesJniFailure".as_ptr(),
        );
        if class.is_null() {
            return;
        }
        let ctor = (f.GetMethodID)(env, class, c"<init>".as_ptr(), c"(I[B)V".as_ptr());
        if ctor.is_null() {
            return;
        }
        let bytes = match new_bytes(env, payload) {
            Ok(bytes) => bytes,
            Err(_) => {
                let fallback = fallback_throw_payload(kind);
                match new_bytes(env, &fallback) {
                    Ok(bytes) => bytes,
                    Err(_) => return,
                }
            }
        };
        if bytes.is_null() {
            return;
        }
        let args = [jvalue { i: kind }, jvalue { l: bytes }];
        let failure = (f.NewObjectA)(env, class, ctor, args.as_ptr());
        if !failure.is_null() {
            (f.Throw)(env, failure);
        }
    }
}

/// The message of a panic, as UniFFI reports it.
fn panic_message(panic: &(dyn Any + Send)) -> String {
    if let Some(s) = panic.downcast_ref::<&'static str>() {
        (*s).to_string()
    } else if let Some(s) = panic.downcast_ref::<String>() {
        s.clone()
    } else {
        "Unknown panic!".to_string()
    }
}

/// Run `f`, and throw its error or its panic as a Java exception. The return value is then
/// `failed`, which the Java side never sees because the exception is pending.
fn call<R>(env: Env, failed: R, f: impl FnOnce() -> FfiResult<R>) -> R {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => {
            let mut buf = Vec::new();
            <FfiError as Lower<UniFfiTag>>::write(e, &mut buf);
            unsafe { throw(env, FAILURE_ERROR, &buf) };
            failed
        }
        Err(panic) => {
            let message = panic_message(panic.as_ref());
            unsafe { throw(env, FAILURE_PANIC, message.as_bytes()) };
            failed
        }
    }
}

/// The options of a query, in UniFFI's serialization of the record.
fn query_opts(bytes: &[u8]) -> FfiResult<QueryOpts> {
    let mut slice = bytes;
    <QueryOpts as Lift<UniFfiTag>>::try_read(&mut slice)
        .map_err(|e| FfiError::new(ErrorKind::Malformed, format!("query options: {e}")))
}

fn utf8(bytes: Vec<u8>) -> FfiResult<String> {
    String::from_utf8(bytes)
        .map_err(|e| FfiError::new(ErrorKind::Malformed, format!("query text: {e}")))
}

// The entry points. Their names follow JNI's mangling of
// io.github.kclejeune.sparkles.jena.internal.ffi.SparklesJni.

#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_abiVersion(
    _env: Env,
    _class: jclass,
) -> jint {
    ABI_VERSION
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_beginRead(
    env: Env,
    _class: jclass,
    dataset: jlong,
) -> jlong {
    call(env, 0, || {
        let ds = unsafe { borrow::<FfiDataset>(dataset) }?;
        Ok(handle(ds.begin_read()))
    })
}

/// Whether the dataset applies RDFS on read, which the small-query routing checks per query.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_rdfsEnabledNative(
    env: Env,
    _class: jclass,
    dataset: jlong,
) -> jboolean {
    call(env, false, || {
        let ds = unsafe { borrow::<FfiDataset>(dataset) }?;
        Ok(ds.rdfs_enabled())
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_containsHead(
    env: Env,
    _class: jclass,
    dataset: jlong,
    pattern: jbyteArray,
) -> jboolean {
    call(env, false, || {
        let pattern = unsafe { read_bytes(env, pattern) }?;
        let ds = unsafe { borrow::<FfiDataset>(dataset) }?;
        ds.contains(pattern)
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_containsRead(
    env: Env,
    _class: jclass,
    txn: jlong,
    pattern: jbyteArray,
) -> jboolean {
    call(env, false, || {
        let pattern = unsafe { read_bytes(env, pattern) }?;
        let t = unsafe { borrow::<FfiReadTxn>(txn) }?;
        t.contains(pattern)
    })
}

/// The answers of a batch of probes on the head snapshot, one byte per pattern.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_containsAllHead(
    env: Env,
    _class: jclass,
    dataset: jlong,
    patterns: jbyteArray,
) -> jbyteArray {
    call(env, null_mut(), || {
        let patterns = unsafe { read_bytes(env, patterns) }?;
        let ds = unsafe { borrow::<FfiDataset>(dataset) }?;
        let found = ds.contains_all(patterns)?;
        unsafe { new_bytes(env, &found) }
    })
}

/// The answers of a batch of probes in a read transaction, one byte per pattern.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_containsAllRead(
    env: Env,
    _class: jclass,
    txn: jlong,
    patterns: jbyteArray,
) -> jbyteArray {
    call(env, null_mut(), || {
        let patterns = unsafe { read_bytes(env, patterns) }?;
        let t = unsafe { borrow::<FfiReadTxn>(txn) }?;
        let found = t.contains_all(patterns)?;
        unsafe { new_bytes(env, &found) }
    })
}

/// The first batch of a `find`, with the cursor's handle (0 when the batch held every
/// match) in `out[0]`. Frees the cursor handle if writing `out[0]` fails.
unsafe fn find_result(env: Env, r: crate::FindResult, out: jlongArray) -> FfiResult<jbyteArray> {
    let array = unsafe { new_bytes(env, &r.batch) }?;
    if array.is_null() {
        // the cursor is dropped here, and the pending OutOfMemoryError reaches Java
        return Ok(null_mut());
    }
    let cursor_handle = r.cursor.map_or(0, handle);
    if let Err(err) = unsafe { set_out(env, out, cursor_handle) } {
        unsafe { free::<FfiCursor>(cursor_handle) };
        return Err(err);
    }
    Ok(array)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_findHead(
    env: Env,
    _class: jclass,
    dataset: jlong,
    pattern: jbyteArray,
    first_rows: jint,
    out: jlongArray,
) -> jbyteArray {
    call(env, null_mut(), || {
        let pattern = unsafe { read_bytes(env, pattern) }?;
        unsafe { check_out(env, out) }?;
        let ds = unsafe { borrow::<FfiDataset>(dataset) }?;
        let r = ds.find(pattern, first_rows.max(0) as u32)?;
        unsafe { find_result(env, r, out) }
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_findRead(
    env: Env,
    _class: jclass,
    txn: jlong,
    pattern: jbyteArray,
    first_rows: jint,
    out: jlongArray,
) -> jbyteArray {
    call(env, null_mut(), || {
        let pattern = unsafe { read_bytes(env, pattern) }?;
        unsafe { check_out(env, out) }?;
        let t = unsafe { borrow::<FfiReadTxn>(txn) }?;
        let r = t.find(pattern, first_rows.max(0) as u32)?;
        unsafe { find_result(env, r, out) }
    })
}

fn cursor_next_with_limit(
    env: Env,
    cursor: jlong,
    max_rows: jint,
    out: jlongArray,
    max_bytes: usize,
) -> jbyteArray {
    call(env, null_mut(), || {
        let c = unsafe { borrow::<FfiCursor>(cursor) }?;
        unsafe { check_out(env, out) }?;
        let array = c.next_batch_deliver(max_rows.max(0) as u32, |b| {
            let array = match unsafe { new_bytes_with_limit(env, &b.batch, max_bytes) } {
                Ok(array) => array,
                Err(err) => return DeliverResult::Terminal(err),
            };
            if array.is_null() {
                // Pending JVM OutOfMemoryError: keep the encoded batch staged for retry.
                return DeliverResult::Retryable(None);
            }
            if let Err(err) = unsafe { set_out(env, out, b.done as jlong) } {
                return DeliverResult::Retryable(Some(err));
            }
            DeliverResult::Delivered(array)
        })?;
        Ok(array.unwrap_or(null_mut()))
    })
}

/// The next batch of a cursor; `out[0]` is 1 when no quads follow it.
/// Validates `out` before advancing, keeps the encoded batch staged on transient JNI
/// failures (rejecting incompatible smaller retry row limits before delivery), and
/// transitions the cursor into a terminal error state releasing its buffer if the encoded
/// batch permanently exceeds JNI's `byte[]` length limit.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_cursorNext(
    env: Env,
    _class: jclass,
    cursor: jlong,
    max_rows: jint,
    out: jlongArray,
) -> jbyteArray {
    cursor_next_with_limit(env, cursor, max_rows, out, MAX_JVM_BYTE_ARRAY_LEN)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_prepareHead(
    env: Env,
    _class: jclass,
    dataset: jlong,
    text: jbyteArray,
    options: jbyteArray,
) -> jlong {
    call(env, 0, || {
        let text = utf8(unsafe { read_bytes(env, text) }?)?;
        let opts = query_opts(&unsafe { read_bytes(env, options) }?)?;
        let ds = unsafe { borrow::<FfiDataset>(dataset) }?;
        Ok(handle(ds.prepare_query(text, opts)?))
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_prepareRead(
    env: Env,
    _class: jclass,
    txn: jlong,
    text: jbyteArray,
    options: jbyteArray,
) -> jlong {
    call(env, 0, || {
        let text = utf8(unsafe { read_bytes(env, text) }?)?;
        let opts = query_opts(&unsafe { read_bytes(env, options) }?)?;
        let t = unsafe { borrow::<FfiReadTxn>(txn) }?;
        Ok(handle(t.prepare_query(text, opts)?))
    })
}

/// `FfiQuery::execute_with`, its `Execution` in UniFFI's serialization of the record.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_execute(
    env: Env,
    _class: jclass,
    query: jlong,
    first_rows: jint,
    auto: jboolean,
) -> jbyteArray {
    call(env, null_mut(), || {
        let q = unsafe { borrow::<FfiQuery>(query) }?;
        let e = q.execute_with(first_rows.max(0) as u32, auto)?;
        let mut buf = Vec::with_capacity(e.batch.len() + 64);
        <Execution as Lower<UniFfiTag>>::write(e, &mut buf);
        unsafe { new_bytes(env, &buf) }
    })
}

/// `FfiQuery::execute_with_timed`, its `TimedExecution` in UniFFI's serialization of the record.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_executeTimed(
    env: Env,
    _class: jclass,
    query: jlong,
    first_rows: jint,
    auto: jboolean,
) -> jbyteArray {
    call(env, null_mut(), || {
        let q = unsafe { borrow::<FfiQuery>(query) }?;
        let te = q.execute_with_timed(first_rows.max(0) as u32, auto)?;
        let mut buf = Vec::with_capacity(te.execution.batch.len() + 72);
        <TimedExecution as Lower<UniFfiTag>>::write(te, &mut buf);
        unsafe { new_bytes(env, &buf) }
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_freeReadTxnNative(
    env: Env,
    _class: jclass,
    txn: jlong,
) {
    call(env, (), || {
        unsafe { free::<FfiReadTxn>(txn) };
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_freeQueryNative(
    env: Env,
    _class: jclass,
    query: jlong,
) {
    call(env, (), || {
        unsafe { free::<FfiQuery>(query) };
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_freeCursorNative(
    env: Env,
    _class: jclass,
    cursor: jlong,
) {
    call(env, (), || {
        unsafe { free::<FfiCursor>(cursor) };
        Ok(())
    })
}

/// A check of the failure paths: `kind` 1 fails with an error, 2 panics, and others
/// return `kind`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_selfTestNative(
    env: Env,
    _class: jclass,
    kind: jint,
) -> jint {
    call(env, -1, || match kind {
        1 => Err(FfiError::new(ErrorKind::Invalid, "the JNI self-test error")),
        2 => panic!("the JNI self-test panic"),
        _ => Ok(kind),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `borrow` reads a handle as the object's address, which holds while UniFFI makes
    /// handles with `Arc::into_raw`.
    #[test]
    fn handles_are_object_addresses() {
        fn check<T: HandleAlloc<UniFfiTag>>(value: Arc<T>) {
            let address = Arc::as_ptr(&value) as usize as jlong;
            let h = handle(value);
            assert_eq!(h, address);
            unsafe { free::<T>(h) };
        }
        let ds = FfiDataset::memory(crate::DatasetOptions {
            blank_node_labels: crate::BlankNodeMode::Dataset,
            read_only: false,
            term_cache_size: 1000,
        });
        let txn = ds.begin_read();
        let query = txn
            .prepare_query("ASK {}".into(), query_opts_for_test())
            .unwrap();
        check(query);
        check(txn);
        check(ds);
    }

    fn query_opts_for_test() -> QueryOpts {
        QueryOpts {
            base_iri: None,
            union_default_graph: None,
            include_inferred: false,
            timeout_ms: None,
            max_rows: None,
            max_memory_bytes: None,
            max_rows_produced: None,
            allow_service: false,
            allow_private_network: false,
            binding_names: vec![],
            binding_values: vec![],
            no_cache: false,
            aggregate_errors: None,
        }
    }

    #[test]
    fn query_options_read_back() {
        let opts = QueryOpts {
            base_iri: Some("http://example.org/".into()),
            union_default_graph: Some(true),
            include_inferred: false,
            timeout_ms: Some(5),
            max_rows: None,
            max_memory_bytes: Some(1 << 20),
            max_rows_produced: None,
            allow_service: false,
            allow_private_network: true,
            binding_names: vec!["x".into()],
            binding_values: vec![1, 2, 3],
            no_cache: true,
            aggregate_errors: None,
        };
        let mut buf = Vec::new();
        <QueryOpts as Lower<UniFfiTag>>::write(opts, &mut buf);
        let back = query_opts(&buf).unwrap();
        assert_eq!(back.max_memory_bytes, Some(1 << 20));
        assert_eq!(back.binding_values, vec![1, 2, 3]);
        assert!(back.no_cache);
        assert!(query_opts(&buf[..3]).is_err());
    }

    mod mock_jni {
        use super::*;
        use jni_sys::{JNINativeInterface_, jarray, jmethodID, jobject, jthrowable};
        use std::cell::RefCell;
        use std::ffi::c_char;

        #[derive(Default)]
        pub struct MockState {
            pub pending_exception: bool,
            pub thrown_kind: Option<jint>,
            pub thrown_payload: Vec<u8>,
            pub fail_new_byte_array: bool,
            pub fail_set_long: bool,
            pub last_long_out: Option<jlong>,
            pub arrays: Vec<Vec<u8>>,
            pub long_array_len: jsize,
        }

        thread_local! {
            static STATE: RefCell<MockState> = RefCell::new(MockState::default());
        }

        unsafe extern "system" fn unimplemented_jni() {
            panic!("unexpected JNI table call in test");
        }

        unsafe extern "system" fn exception_check(_env: Env) -> jboolean {
            STATE.with(|s| s.borrow().pending_exception)
        }

        unsafe extern "system" fn find_class(_env: Env, _name: *const c_char) -> jclass {
            1usize as jclass
        }

        unsafe extern "system" fn get_method_id(
            _env: Env,
            _class: jclass,
            _name: *const c_char,
            _sig: *const c_char,
        ) -> jmethodID {
            2usize as jmethodID
        }

        unsafe extern "system" fn new_byte_array(_env: Env, len: jsize) -> jbyteArray {
            STATE.with(|s| {
                let mut st = s.borrow_mut();
                if st.fail_new_byte_array {
                    st.pending_exception = true;
                    return null_mut();
                }
                st.arrays.push(vec![0u8; len.max(0) as usize]);
                st.arrays.len() as jbyteArray
            })
        }

        unsafe extern "system" fn set_byte_array_region(
            _env: Env,
            array: jbyteArray,
            start: jsize,
            len: jsize,
            buf: *const jbyte,
        ) {
            let idx = (array as usize).checked_sub(1).unwrap();
            let src = unsafe { std::slice::from_raw_parts(buf as *const u8, len as usize) };
            STATE.with(|s| {
                let mut st = s.borrow_mut();
                let dst = &mut st.arrays[idx];
                dst[start as usize..start as usize + len as usize].copy_from_slice(src);
            });
        }

        unsafe extern "system" fn get_array_length(_env: Env, array: jarray) -> jsize {
            if array as usize == LONG_ARRAY_TAG {
                return STATE.with(|s| s.borrow().long_array_len);
            }
            let idx = (array as usize).checked_sub(1).unwrap();
            STATE.with(|s| s.borrow().arrays[idx].len() as jsize)
        }

        unsafe extern "system" fn get_byte_array_region(
            _env: Env,
            array: jbyteArray,
            start: jsize,
            len: jsize,
            buf: *mut jbyte,
        ) {
            let idx = (array as usize).checked_sub(1).unwrap();
            STATE.with(|s| {
                let st = s.borrow();
                let src = &st.arrays[idx][start as usize..start as usize + len as usize];
                unsafe {
                    std::ptr::copy_nonoverlapping(src.as_ptr(), buf as *mut u8, src.len());
                }
            });
        }

        unsafe extern "system" fn set_long_array_region(
            _env: Env,
            _array: jlongArray,
            _start: jsize,
            _len: jsize,
            buf: *const jlong,
        ) {
            STATE.with(|s| {
                let mut st = s.borrow_mut();
                if st.fail_set_long {
                    st.pending_exception = true;
                } else {
                    st.last_long_out = Some(unsafe { *buf });
                }
            });
        }

        unsafe extern "system" fn new_object_a(
            _env: Env,
            _class: jclass,
            _method: jmethodID,
            args: *const jvalue,
        ) -> jobject {
            let kind = unsafe { (*args).i };
            let arr = unsafe { (*args.add(1)).l as jbyteArray };
            let idx = (arr as usize).checked_sub(1).unwrap();
            STATE.with(|s| {
                let mut st = s.borrow_mut();
                st.thrown_kind = Some(kind);
                st.thrown_payload = st.arrays[idx].clone();
            });
            3usize as jobject
        }

        unsafe extern "system" fn throw_obj(_env: Env, _obj: jthrowable) -> jint {
            STATE.with(|s| s.borrow_mut().pending_exception = true);
            0
        }

        pub const LONG_ARRAY_TAG: usize = 0x10000;

        pub struct Harness {
            _table: Box<JNINativeInterface_>,
            jni_env: JNIEnv,
        }

        impl Harness {
            pub fn new() -> Self {
                STATE.with(|s| *s.borrow_mut() = MockState::default());
                let words =
                    std::mem::size_of::<JNINativeInterface_>() / std::mem::size_of::<usize>();
                let mut raw = vec![unimplemented_jni as *const () as usize; words];
                // SAFETY: JNINativeInterface_ is a C struct of pointer-sized fields.
                let mut table: Box<JNINativeInterface_> = unsafe {
                    let mut boxed = Box::<JNINativeInterface_>::new_uninit();
                    std::ptr::copy_nonoverlapping(
                        raw.as_mut_ptr() as *const u8,
                        boxed.as_mut_ptr() as *mut u8,
                        std::mem::size_of::<JNINativeInterface_>(),
                    );
                    boxed.assume_init()
                };
                table.v1_6.ExceptionCheck = exception_check;
                table.v1_6.FindClass = find_class;
                table.v1_6.GetMethodID = get_method_id;
                table.v1_6.NewByteArray = new_byte_array;
                table.v1_6.SetByteArrayRegion = set_byte_array_region;
                table.v1_6.GetArrayLength = get_array_length;
                table.v1_6.GetByteArrayRegion = get_byte_array_region;
                table.v1_6.SetLongArrayRegion = set_long_array_region;
                table.v1_6.NewObjectA = new_object_a;
                table.v1_6.Throw = throw_obj;
                let jni_env: JNIEnv = &*table;
                Self {
                    _table: table,
                    jni_env,
                }
            }

            pub fn env(&mut self) -> Env {
                &mut self.jni_env
            }

            pub fn push_bytes(&self, bytes: &[u8]) -> jbyteArray {
                STATE.with(|s| {
                    let mut st = s.borrow_mut();
                    st.arrays.push(bytes.to_vec());
                    st.arrays.len() as jbyteArray
                })
            }

            pub fn set_long_array(&self, len: jsize, fail_write: bool) -> jlongArray {
                STATE.with(|s| {
                    let mut st = s.borrow_mut();
                    st.long_array_len = len;
                    st.fail_set_long = fail_write;
                });
                LONG_ARRAY_TAG as jlongArray
            }

            pub fn set_fail_new_byte_array(&self, fail: bool) {
                STATE.with(|s| s.borrow_mut().fail_new_byte_array = fail);
            }

            pub fn bytes_of(&self, array: jbyteArray) -> Vec<u8> {
                let idx = (array as usize).checked_sub(1).unwrap();
                STATE.with(|s| s.borrow().arrays[idx].clone())
            }

            pub fn last_long_out(&self) -> Option<jlong> {
                STATE.with(|s| s.borrow().last_long_out)
            }

            pub fn take_thrown_error(&self) -> (bool, Option<jint>, Option<FfiError>) {
                STATE.with(|s| {
                    let mut st = s.borrow_mut();
                    let pending = std::mem::take(&mut st.pending_exception);
                    let kind = st.thrown_kind.take();
                    let payload = std::mem::take(&mut st.thrown_payload);
                    let err = if kind == Some(FAILURE_ERROR) && !payload.is_empty() {
                        let mut slice = payload.as_slice();
                        <FfiError as Lift<UniFfiTag>>::try_read(&mut slice).ok()
                    } else {
                        None
                    };
                    (pending, kind, err)
                })
            }
        }
    }

    #[test]
    fn zero_handle_rejected_across_all_twelve_jni_entry_points() {
        let mut h = mock_jni::Harness::new();
        let empty = h.push_bytes(&[]);
        let ask = h.push_bytes(b"ASK {}");
        let mut opts_bytes = Vec::new();
        <QueryOpts as Lower<UniFfiTag>>::write(query_opts_for_test(), &mut opts_bytes);
        let opts_arr = h.push_bytes(&opts_bytes);
        let out = h.set_long_array(1, false);

        let assert_null_handle_error = |h: &mock_jni::Harness, name: &str| {
            let (pending, kind, err) = h.take_thrown_error();
            assert!(pending, "{name}: expected pending exception");
            assert_eq!(kind, Some(FAILURE_ERROR), "{name}: expected FAILURE_ERROR");
            let err = err.unwrap_or_else(|| panic!("{name}: expected lifted FfiError"));
            assert_eq!(err.kind(), ErrorKind::Invalid, "{name}");
            assert!(
                err.to_string().contains("null native handle"),
                "{name}: {err:?}"
            );
        };

        assert_eq!(
            Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_beginRead(
                h.env(),
                null_mut(),
                0
            ),
            0
        );
        assert_null_handle_error(&h, "beginRead");

        assert!(
            !Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_rdfsEnabledNative(
                h.env(),
                null_mut(),
                0
            )
        );
        assert_null_handle_error(&h, "rdfsEnabledNative");

        assert!(
            !Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_containsHead(
                h.env(),
                null_mut(),
                0,
                empty
            )
        );
        assert_null_handle_error(&h, "containsHead");

        assert!(
            !Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_containsRead(
                h.env(),
                null_mut(),
                0,
                empty
            )
        );
        assert_null_handle_error(&h, "containsRead");

        assert!(
            Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_containsAllHead(
                h.env(),
                null_mut(),
                0,
                empty
            )
            .is_null()
        );
        assert_null_handle_error(&h, "containsAllHead");

        assert!(
            Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_containsAllRead(
                h.env(),
                null_mut(),
                0,
                empty
            )
            .is_null()
        );
        assert_null_handle_error(&h, "containsAllRead");

        assert!(
            Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_findHead(
                h.env(),
                null_mut(),
                0,
                empty,
                10,
                out
            )
            .is_null()
        );
        assert_null_handle_error(&h, "findHead");

        assert!(
            Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_findRead(
                h.env(),
                null_mut(),
                0,
                empty,
                10,
                out
            )
            .is_null()
        );
        assert_null_handle_error(&h, "findRead");

        assert!(
            Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_cursorNext(
                h.env(),
                null_mut(),
                0,
                10,
                out
            )
            .is_null()
        );
        assert_null_handle_error(&h, "cursorNext");

        assert_eq!(
            Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_prepareHead(
                h.env(),
                null_mut(),
                0,
                ask,
                opts_arr
            ),
            0
        );
        assert_null_handle_error(&h, "prepareHead");

        assert_eq!(
            Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_prepareRead(
                h.env(),
                null_mut(),
                0,
                ask,
                opts_arr
            ),
            0
        );
        assert_null_handle_error(&h, "prepareRead");

        assert!(
            Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_execute(
                h.env(),
                null_mut(),
                0,
                10,
                false
            )
            .is_null()
        );
        assert_null_handle_error(&h, "execute");
    }

    #[test]
    fn find_result_frees_cursor_when_out_array_fails() {
        let ds = FfiDataset::memory(crate::DatasetOptions {
            blank_node_labels: crate::BlankNodeMode::Dataset,
            read_only: false,
            term_cache_size: 1000,
        });
        ds.load_bytes(
            b"<http://e/s> <http://e/p> <http://e/o1> .\n<http://e/s> <http://e/p> <http://e/o2> .\n"
                .to_vec(),
            "nt".into(),
            None,
            None,
        )
        .unwrap();

        let make_find = || {
            let r = ds.find(vec![0, 0, 0, 0], 1).unwrap();
            let weak = Arc::downgrade(r.cursor.as_ref().expect("expected open cursor"));
            (r, weak)
        };

        // 1. Null `out` array: must refuse cleanly and drop the cursor.
        let mut h = mock_jni::Harness::new();
        let (r, weak) = make_find();
        let res = call(h.env(), null_mut(), || unsafe {
            find_result(h.env(), r, null_mut())
        });
        assert!(res.is_null());
        assert_eq!(weak.strong_count(), 0, "cursor leaked on null out array");
        let (pending, kind, _) = h.take_thrown_error();
        assert!(pending && kind == Some(FAILURE_ERROR));

        // 2. Zero-length `out` array: must refuse cleanly and drop the cursor.
        let out_short = h.set_long_array(0, false);
        let (r, weak) = make_find();
        let res = call(h.env(), null_mut(), || unsafe {
            find_result(h.env(), r, out_short)
        });
        assert!(res.is_null());
        assert_eq!(weak.strong_count(), 0, "cursor leaked on short out array");
        let (pending, kind, _) = h.take_thrown_error();
        assert!(pending && kind == Some(FAILURE_ERROR));

        // 3. `SetLongArrayRegion` leaves a JVM exception pending: must drop the cursor
        //    and preserve the pending exception.
        let out_fail = h.set_long_array(1, true);
        let (r, weak) = make_find();
        let res = call(h.env(), null_mut(), || unsafe {
            find_result(h.env(), r, out_fail)
        });
        assert!(res.is_null());
        assert_eq!(
            weak.strong_count(),
            0,
            "cursor leaked on SetLongArrayRegion exception"
        );
        let (pending, _, _) = h.take_thrown_error();
        assert!(pending);
    }

    #[test]
    fn oversized_byte_array_length_returns_error_instead_of_silent_null() {
        let max = MAX_JVM_BYTE_ARRAY_LEN;
        assert_eq!(checked_jni_len_with(0, max).unwrap(), 0);
        assert_eq!(checked_jni_len_with(max, max).unwrap(), i32::MAX - 8);
        for bad in [
            max + 1,
            i32::MAX as usize - 1,
            i32::MAX as usize,
            i32::MAX as usize + 1,
        ] {
            let err = checked_jni_len_with(bad, max).unwrap_err();
            assert_eq!(err.kind(), ErrorKind::Other, "len={bad}");
            assert!(
                err.to_string().contains("maximum length"),
                "len={bad}: {err:?}"
            );
        }
    }

    #[test]
    fn fallback_throw_payload_matches_kind_wire_format() {
        let err_bytes = fallback_throw_payload(FAILURE_ERROR);
        let mut slice = err_bytes.as_slice();
        let lifted = <FfiError as Lift<UniFfiTag>>::try_read(&mut slice)
            .expect("FAILURE_ERROR fallback must decode as a UniFFI FfiError");
        assert!(slice.is_empty());
        assert_eq!(lifted.kind(), ErrorKind::Other);
        assert!(lifted.to_string().contains("maximum byte array length"));

        let panic_bytes = fallback_throw_payload(FAILURE_PANIC);
        let text = std::str::from_utf8(&panic_bytes).unwrap();
        assert!(text.contains("maximum byte array length"));
    }

    #[test]
    fn cursor_next_preserves_batch_and_dictionary_across_jni_failures() {
        let ds = FfiDataset::memory(crate::DatasetOptions {
            blank_node_labels: crate::BlankNodeMode::Dataset,
            read_only: false,
            term_cache_size: 1000,
        });
        // Quads 2 and 3 share `<http://e/shared>`, which is not in batch 1, so losing
        // batch 2 would also drop `<http://e/shared>`'s dictionary definition.
        ds.load_bytes(
            concat!(
                "<http://e/s1> <http://e/p> <http://e/o1> .\n",
                "<http://e/s2> <http://e/p> <http://e/shared> .\n",
                "<http://e/s3> <http://e/p> <http://e/shared> .\n",
            )
            .as_bytes()
            .to_vec(),
            "nt".into(),
            None,
            None,
        )
        .unwrap();

        let ref_find = ds.find(vec![0, 0, 0, 0], 1).unwrap();
        let ref_cursor = ref_find.cursor.unwrap();
        let ref_b2 = ref_cursor.next_batch(1).unwrap();
        assert!(!ref_b2.done);
        let ref_b3 = ref_cursor.next_batch(1).unwrap();
        assert!(ref_b3.done);

        // 1. Short `out` array fails before advancing; retry returns exact batch 2 and 3.
        let mut h = mock_jni::Harness::new();
        let c1 = handle(ds.find(vec![0, 0, 0, 0], 1).unwrap().cursor.unwrap());
        let short_out = h.set_long_array(0, false);
        assert!(
            Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_cursorNext(
                h.env(),
                null_mut(),
                c1,
                1,
                short_out
            )
            .is_null()
        );
        let (pending, kind, _) = h.take_thrown_error();
        assert!(pending && kind == Some(FAILURE_ERROR));
        let ok_out = h.set_long_array(1, false);
        let arr2 = Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_cursorNext(
            h.env(),
            null_mut(),
            c1,
            1,
            ok_out,
        );
        assert!(!arr2.is_null());
        assert_eq!(h.bytes_of(arr2), ref_b2.batch);
        assert_eq!(h.last_long_out(), Some(0));
        let arr3 = Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_cursorNext(
            h.env(),
            null_mut(),
            c1,
            1,
            ok_out,
        );
        assert!(!arr3.is_null());
        assert_eq!(h.bytes_of(arr3), ref_b3.batch);
        assert_eq!(h.last_long_out(), Some(1));
        unsafe { free::<FfiCursor>(c1) };

        // 2. `NewByteArray` OOM stages batch 2; retry delivers the exact staged batch 2 and 3.
        let mut h = mock_jni::Harness::new();
        let c2 = handle(ds.find(vec![0, 0, 0, 0], 1).unwrap().cursor.unwrap());
        let ok_out = h.set_long_array(1, false);
        h.set_fail_new_byte_array(true);
        assert!(
            Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_cursorNext(
                h.env(),
                null_mut(),
                c2,
                1,
                ok_out
            )
            .is_null()
        );
        let (pending, _, _) = h.take_thrown_error();
        assert!(pending);
        h.set_fail_new_byte_array(false);
        let arr2 = Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_cursorNext(
            h.env(),
            null_mut(),
            c2,
            1,
            ok_out,
        );
        assert!(!arr2.is_null());
        assert_eq!(h.bytes_of(arr2), ref_b2.batch);
        assert_eq!(h.last_long_out(), Some(0));
        let arr3 = Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_cursorNext(
            h.env(),
            null_mut(),
            c2,
            1,
            ok_out,
        );
        assert!(!arr3.is_null());
        assert_eq!(h.bytes_of(arr3), ref_b3.batch);
        assert_eq!(h.last_long_out(), Some(1));
        unsafe { free::<FfiCursor>(c2) };

        // 3. `SetLongArrayRegion` exception stages batch 2; retry delivers exact batch 2 and 3.
        let mut h = mock_jni::Harness::new();
        let c3 = handle(ds.find(vec![0, 0, 0, 0], 1).unwrap().cursor.unwrap());
        let fail_out = h.set_long_array(1, true);
        assert!(
            Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_cursorNext(
                h.env(),
                null_mut(),
                c3,
                1,
                fail_out
            )
            .is_null()
        );
        let (pending, _, _) = h.take_thrown_error();
        assert!(pending);
        let ok_out = h.set_long_array(1, false);
        let arr2 = Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_cursorNext(
            h.env(),
            null_mut(),
            c3,
            1,
            ok_out,
        );
        assert!(!arr2.is_null());
        assert_eq!(h.bytes_of(arr2), ref_b2.batch);
        assert_eq!(h.last_long_out(), Some(0));
        let arr3 = Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_cursorNext(
            h.env(),
            null_mut(),
            c3,
            1,
            ok_out,
        );
        assert!(!arr3.is_null());
        assert_eq!(h.bytes_of(arr3), ref_b3.batch);
        assert_eq!(h.last_long_out(), Some(1));
        unsafe { free::<FfiCursor>(c3) };
    }

    #[test]
    fn staged_batch_rejects_smaller_retry_and_honors_same_size_retry() {
        let ds = FfiDataset::memory(crate::DatasetOptions {
            blank_node_labels: crate::BlankNodeMode::Dataset,
            read_only: false,
            term_cache_size: 1000,
        });
        ds.load_bytes(
            concat!(
                "<http://e/s1> <http://e/p> <http://e/o1> .\n",
                "<http://e/s2> <http://e/p> <http://e/o2> .\n",
                "<http://e/s3> <http://e/p> <http://e/o3> .\n",
            )
            .as_bytes()
            .to_vec(),
            "nt".into(),
            None,
            None,
        )
        .unwrap();

        let ref_two = ds
            .find(vec![0, 0, 0, 0], 1)
            .unwrap()
            .cursor
            .unwrap()
            .next_batch(2)
            .unwrap();
        assert!(ref_two.done);

        let mut h = mock_jni::Harness::new();
        let c = handle(ds.find(vec![0, 0, 0, 0], 1).unwrap().cursor.unwrap());
        let ok_out = h.set_long_array(1, false);

        // Stage a 2-row batch via transient NewByteArray OOM.
        h.set_fail_new_byte_array(true);
        assert!(
            Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_cursorNext(
                h.env(),
                null_mut(),
                c,
                2,
                ok_out
            )
            .is_null()
        );
        let (pending, _, _) = h.take_thrown_error();
        assert!(pending);
        h.set_fail_new_byte_array(false);

        // Retrying with a smaller row limit (`1 < 2`) must be rejected explicitly before
        // delivery rather than returning 2 rows and marking the cursor done.
        assert!(
            Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_cursorNext(
                h.env(),
                null_mut(),
                c,
                1,
                ok_out
            )
            .is_null()
        );
        let (pending, kind, err) = h.take_thrown_error();
        assert!(pending && kind == Some(FAILURE_ERROR));
        let err = err.expect("expected lifted FfiError");
        assert_eq!(err.kind(), ErrorKind::Invalid);
        assert!(err.to_string().contains("staged batch"), "{err:?}");

        // Retrying with the original compatible row limit (`2`) succeeds byte-for-byte.
        let arr = Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_cursorNext(
            h.env(),
            null_mut(),
            c,
            2,
            ok_out,
        );
        assert!(!arr.is_null());
        assert_eq!(h.bytes_of(arr), ref_two.batch);
        assert_eq!(h.last_long_out(), Some(1));
        unsafe { free::<FfiCursor>(c) };
    }

    #[test]
    fn oversized_jni_batch_releases_cursor_state_into_terminal_error() {
        let ds = FfiDataset::memory(crate::DatasetOptions {
            blank_node_labels: crate::BlankNodeMode::Dataset,
            read_only: false,
            term_cache_size: 1000,
        });
        ds.load_bytes(
            concat!(
                "<http://e/s1> <http://e/p> <http://e/o1> .\n",
                "<http://e/s2> <http://e/p> <http://e/o2> .\n",
                "<http://e/s3> <http://e/p> <http://e/o3> .\n",
            )
            .as_bytes()
            .to_vec(),
            "nt".into(),
            None,
            None,
        )
        .unwrap();

        let mut h = mock_jni::Harness::new();
        let cursor_arc = ds.find(vec![0, 0, 0, 0], 1).unwrap().cursor.unwrap();
        let c = handle(cursor_arc.clone());
        let ok_out = h.set_long_array(1, false);

        // Inject a small JNI byte-array limit so the encoded batch hits the permanent
        // size refusal path.
        assert!(cursor_next_with_limit(h.env(), c, 2, ok_out, 8).is_null());
        let (pending, kind, err) = h.take_thrown_error();
        assert!(pending && kind == Some(FAILURE_ERROR));
        let err = err.expect("expected lifted FfiError");
        assert_eq!(err.kind(), ErrorKind::Other);
        assert!(err.to_string().contains("maximum length"), "{err:?}");

        // Subsequent calls must observe the terminal error rather than silently skipping
        // the undelivered rows or returning an empty `done` batch.
        let Err(again) = cursor_arc.next_batch(1) else {
            panic!("expected terminal error after oversized JNI batch");
        };
        assert_eq!(again.kind(), ErrorKind::Other);
        assert!(again.to_string().contains("maximum length"), "{again:?}");

        assert!(
            Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_cursorNext(
                h.env(),
                null_mut(),
                c,
                1,
                ok_out
            )
            .is_null()
        );
        let (pending, kind, err) = h.take_thrown_error();
        assert!(pending && kind == Some(FAILURE_ERROR));
        assert_eq!(err.unwrap().kind(), ErrorKind::Other);

        unsafe { free::<FfiCursor>(c) };
    }
}

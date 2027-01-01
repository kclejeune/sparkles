//! Hand-written JNI entry points for the calls that small reads make most often (P04 §5.4).
//!
//! Every other call goes through UniFFI and JNA. These functions call the same Rust methods
//! as the UniFFI exports and pass the same bytes, so only the transport changes. They take
//! the handles that UniFFI gave the Kotlin objects and borrow the objects behind them. The
//! Kotlin side holds the object's UniFFI call counter and a `Reference.reachabilityFence`
//! for the duration of the call (`uniffiBorrowHandle`, added to the generated classes by
//! the `ffiBindings` task), so neither explicit `close()` nor GC / `Cleaner` can free the
//! object while it is borrowed. Objects these functions create are handed
//! out as UniFFI handles, which the Kotlin side wraps in the generated classes, and freed
//! as UniFFI frees them.
//!
//! An error is thrown as `SparklesJniFailure` carrying the error in UniFFI's own
//! serialization, which the Kotlin side reads back with the generated converter, and a
//! panic is thrown as one carrying its message, which becomes UniFFI's
//! `InternalException`. Neither unwinds through the JVM.
//!
//! The signatures name the wrappers of the `typed` module, which hold the environment, the
//! references and the handles for the length of the call and make every JNI call, so the
//! entry points themselves need no unsafe block.

use crate::error::{ErrorKind, FfiError, FfiResult};
use crate::query::{Execution, FfiQuery, FfiQueryKind, QueryOpts};
use crate::read::{Batch, DeliverResult, FfiCursor, contains_terms};
use crate::{FfiDataset, FfiReadTxn, FfiSelectCursor, FfiWriteTxn, UniFfiTag};
use jni_sys::{jboolean, jint, jlong, jsize};
use std::any::Any;
use std::panic::{AssertUnwindSafe, catch_unwind};
use typed::{
    FAILURE_ERROR, FAILURE_PANIC, JByteArray, JByteBuffer, JClass, JHandle, JLongArray,
    JObjectArray, JRef, JniEnv, MAX_JVM_BYTE_ARRAY_LEN, OwnedHandle,
};
use uniffi::{Lift, Lower};

mod typed;

/// Changes when an entry point's signature or serialized wire layout changes; the Kotlin side
/// checks it before turning these calls on.
pub(crate) const ABI_VERSION: jint = 9;

/// The message of a panic, as UniFFI reports it.
#[cold]
#[inline(never)]
pub(crate) fn panic_message(panic: &(dyn Any + Send)) -> String {
    if let Some(s) = panic.downcast_ref::<&'static str>() {
        (*s).to_string()
    } else if let Some(s) = panic.downcast_ref::<String>() {
        s.clone()
    } else {
        "Unknown panic!".to_string()
    }
}

/// Drop a panic's payload, whose destructor may panic too, as a foreign callback's can.
#[cold]
#[inline(never)]
pub(crate) fn discard_panic(panic: Box<dyn Any + Send>) {
    if let Err(nested) = catch_unwind(AssertUnwindSafe(|| drop(panic))) {
        std::mem::forget(nested);
    }
}

/// Run `f`, and throw its error or its panic as a Java exception. The return value is then
/// `failed`, which the Java side never sees because the exception is pending.
fn call<R>(env: JniEnv<'_>, failed: R, f: impl FnOnce() -> FfiResult<R>) -> R {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => {
            let mut buf = Vec::new();
            <FfiError as Lower<UniFfiTag>>::write(e, &mut buf);
            env.throw(FAILURE_ERROR, &buf);
            failed
        }
        Err(panic) => {
            let message = panic_message(panic.as_ref());
            discard_panic(panic);
            env.throw(FAILURE_PANIC, message.as_bytes());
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

// SAFETY: unique JNI-mangled symbol name exported for JVM native method resolution.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_abiVersion(
    _env: JniEnv<'_>,
    _class: JClass<'_>,
) -> jint {
    ABI_VERSION
}

// SAFETY: unique JNI-mangled symbol name exported for JVM native method resolution.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_beginRead(
    env: JniEnv<'_>,
    _class: JClass<'_>,
    dataset: JHandle<'_, FfiDataset>,
) -> OwnedHandle<FfiReadTxn> {
    call(env, OwnedHandle::null(), || {
        let ds = dataset.borrow()?;
        Ok(OwnedHandle::new(ds.begin_read()))
    })
}

/// Whether direct graph reads would miss the query inference defaults.
// SAFETY: unique JNI-mangled symbol name exported for JVM native method resolution.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_hasQueryInferenceNative(
    env: JniEnv<'_>,
    _class: JClass<'_>,
    dataset: JHandle<'_, FfiDataset>,
) -> jboolean {
    call(env, false, || {
        let ds = dataset.borrow()?;
        Ok(ds.has_query_inference())
    })
}

// SAFETY: unique JNI-mangled symbol name exported for JVM native method resolution.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_containsHead(
    env: JniEnv<'_>,
    _class: JClass<'_>,
    dataset: JHandle<'_, FfiDataset>,
    pattern: JByteArray<'_>,
    len: jint,
) -> jboolean {
    call(env, false, || {
        let pattern = env.read_prefix(pattern, len)?;
        let ds = dataset.borrow()?;
        ds.contains_bytes(&pattern)
    })
}

// SAFETY: unique JNI-mangled symbol name exported for JVM native method resolution.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_containsRead(
    env: JniEnv<'_>,
    _class: JClass<'_>,
    txn: JHandle<'_, FfiReadTxn>,
    pattern: JByteArray<'_>,
    len: jint,
) -> jboolean {
    call(env, false, || {
        let pattern = env.read_prefix(pattern, len)?;
        let t = txn.borrow()?;
        t.contains_bytes(&pattern)
    })
}

/// The number of quads that match a pattern, the first `len` bytes of `pattern`.
// SAFETY: unique JNI-mangled symbol name exported for JVM native method resolution.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_countHead(
    env: JniEnv<'_>,
    _class: JClass<'_>,
    dataset: JHandle<'_, FfiDataset>,
    pattern: JByteArray<'_>,
    len: jint,
) -> jlong {
    call(env, 0, || {
        let pattern = env.read_prefix(pattern, len)?;
        let ds = dataset.borrow()?;
        Ok(ds.count_bytes(&pattern)?.min(i64::MAX as u64) as jlong)
    })
}

/// The number of quads that match a pattern, the first `len` bytes of `pattern`.
// SAFETY: unique JNI-mangled symbol name exported for JVM native method resolution.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_countRead(
    env: JniEnv<'_>,
    _class: JClass<'_>,
    txn: JHandle<'_, FfiReadTxn>,
    pattern: JByteArray<'_>,
    len: jint,
) -> jlong {
    call(env, 0, || {
        let pattern = env.read_prefix(pattern, len)?;
        let t = txn.borrow()?;
        Ok(t.count_bytes(&pattern)?.min(i64::MAX as u64) as jlong)
    })
}

/// The answers of a batch of probes on the head snapshot, one byte per pattern.
// SAFETY: unique JNI-mangled symbol name exported for JVM native method resolution.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_containsAllHead<
    'l,
>(
    env: JniEnv<'l>,
    _class: JClass<'l>,
    dataset: JHandle<'l, FfiDataset>,
    patterns: JByteArray<'l>,
) -> JByteArray<'l> {
    call(env, JRef::null(), || {
        let patterns = env.read_bytes(patterns)?;
        let ds = dataset.borrow()?;
        let found = ds.contains_all(patterns)?;
        env.new_bytes(&found)
    })
}

/// The answers of a batch of probes in a read transaction, one byte per pattern.
// SAFETY: unique JNI-mangled symbol name exported for JVM native method resolution.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_containsAllRead<
    'l,
>(
    env: JniEnv<'l>,
    _class: JClass<'l>,
    txn: JHandle<'l, FfiReadTxn>,
    patterns: JByteArray<'l>,
) -> JByteArray<'l> {
    call(env, JRef::null(), || {
        let patterns = env.read_bytes(patterns)?;
        let t = txn.borrow()?;
        let found = t.contains_all(patterns)?;
        env.new_bytes(&found)
    })
}

/// The first batch of a `find`, with the cursor's handle (0 when the batch held every
/// match) in `out[0]`. Frees the cursor handle if writing `out[0]` fails.
fn find_result<'l>(
    env: JniEnv<'l>,
    r: crate::FindResult,
    out: JLongArray<'l>,
) -> FfiResult<JByteArray<'l>> {
    let array = env.new_bytes(&r.batch)?;
    if array.is_null() {
        // the cursor is dropped here, and the pending OutOfMemoryError reaches Java
        return Ok(JRef::null());
    }
    let cursor = r.cursor.map_or(OwnedHandle::null(), OwnedHandle::new);
    if let Err(err) = env.set_outs(out, &[cursor.as_raw()]) {
        // Java never saw the handle
        cursor.free()?;
        return Err(err);
    }
    Ok(array)
}

// Optional ABI-8 extensions. Older libraries lack this probe, in which
// case Kotlin uses the original calls and filters defaults locally.
// SAFETY: unique JNI-mangled symbol.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_readExtensions(
    _env: JniEnv<'_>,
    _class: JClass<'_>,
) -> jint {
    2
}

/// `contains`, with the ids of the pattern's terms for `containsTermsNative` in `out`.
// SAFETY: unique JNI-mangled symbol.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_resolveTermsNative(
    env: JniEnv<'_>,
    _class: JClass<'_>,
    dataset: JHandle<'_, FfiDataset>,
    txn: JHandle<'_, FfiReadTxn>,
    pattern: JByteArray<'_>,
    len: jint,
    out: JLongArray<'_>,
) -> jboolean {
    call(env, false, || {
        let pattern = env.read_prefix(pattern, len)?;
        let mut ids = [0; 6];
        let answer = if !txn.is_null() {
            let t = txn.borrow()?;
            t.reader(&t.ds.labels()).resolve_terms(&pattern, &mut ids)?
        } else {
            let ds = dataset.borrow()?;
            ds.reader(&ds.head(), &ds.inner.labels())
                .resolve_terms(&pattern, &mut ids)?
        };
        env.set_outs(out, &ids)?;
        Ok(answer)
    })
}

/// Whether the quad of four ids is there: 1 or 0, or -1 when the ids say nothing about
/// what the dataset or the transaction reads.
// SAFETY: unique JNI-mangled symbol.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_containsTermsNative(
    env: JniEnv<'_>,
    _class: JClass<'_>,
    dataset: JHandle<'_, FfiDataset>,
    txn: JHandle<'_, FfiReadTxn>,
    uid: jlong,
    added: jlong,
    s: jlong,
    p: jlong,
    o: jlong,
    g: jlong,
) -> jint {
    call(env, -1, || {
        let ids = [s, p, o, g].map(|v| sparkles::id::Id(v as u64));
        let probe =
            |snap: &sparkles::store::Snapshot| contains_terms(snap, uid as u64, added as u64, &ids);
        let answer = if !txn.is_null() {
            probe(&txn.borrow()?.snap)?
        } else {
            probe(&dataset.borrow()?.head())?
        };
        Ok(answer.map_or(-1, i32::from))
    })
}

// SAFETY: unique JNI-mangled symbol.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_executeOneShotNative<
    'l,
>(
    env: JniEnv<'l>,
    _class: JClass<'l>,
    dataset: JHandle<'l, FfiDataset>,
    txn: JHandle<'l, FfiReadTxn>,
    patterns: JByteArray<'l>,
) -> JByteArray<'l> {
    call(env, JRef::null(), || {
        let patterns = env.read_bytes(patterns)?;
        let result = if !txn.is_null() {
            let t = txn.borrow()?;
            t.reader(&t.ds.labels()).execute_one_shot(&patterns)?
        } else {
            let ds = dataset.borrow()?;
            ds.reader(&ds.head(), &ds.inner.labels())
                .execute_one_shot(&patterns)?
        };
        match result {
            Some(bytes) => env.new_bytes(&bytes),
            None => Ok(JRef::null()),
        }
    })
}

// SAFETY: unique JNI-mangled symbol.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_findNamedNative<
    'l,
>(
    env: JniEnv<'l>,
    _class: JClass<'l>,
    dataset: JHandle<'l, FfiDataset>,
    txn: JHandle<'l, FfiReadTxn>,
    pattern: JByteArray<'l>,
    len: jint,
    first_rows: jint,
    out: JLongArray<'l>,
) -> JByteArray<'l> {
    call(env, JRef::null(), || {
        env.check_out(out, 1)?;
        let pattern = env.read_prefix(pattern, len)?;
        let rows = first_rows.max(0) as u32;
        let result = if !txn.is_null() {
            let t = txn.borrow()?;
            t.reader(&t.ds.labels())
                .find_filtered(&pattern, rows, true)?
        } else {
            let ds = dataset.borrow()?;
            ds.reader(&ds.head(), &ds.inner.labels())
                .find_filtered(&pattern, rows, true)?
        };
        find_result(env, result, out)
    })
}

// SAFETY: unique JNI-mangled symbol.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_cursorDirect(
    env: JniEnv<'_>,
    _class: JClass<'_>,
    cursor: JHandle<'_, FfiCursor>,
    rows: jint,
    buffer: JByteBuffer<'_>,
) -> jlong {
    call(env, 0, || {
        if buffer.is_null() {
            return Ok(0);
        }
        let c = cursor.borrow()?;
        let Some(mut buffer) = env.direct_buffer(buffer) else {
            return Ok(0);
        };
        let result = c.next_batch_deliver(rows.max(0) as u32, |batch| {
            if !buffer.write(&batch.batch) {
                // Leave the frame staged for the original byte[] path.
                return DeliverResult::Retryable(None);
            }
            let n = batch.batch.len();
            DeliverResult::Delivered(((n as jlong) << 1) | batch.done as jlong)
        })?;
        Ok(result.unwrap_or(0))
    })
}

// SAFETY: unique JNI-mangled symbol name exported for JVM native method resolution.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_findHead<
    'l,
>(
    env: JniEnv<'l>,
    _class: JClass<'l>,
    dataset: JHandle<'l, FfiDataset>,
    pattern: JByteArray<'l>,
    len: jint,
    first_rows: jint,
    out: JLongArray<'l>,
) -> JByteArray<'l> {
    call(env, JRef::null(), || {
        let pattern = env.read_prefix(pattern, len)?;
        env.check_out(out, 1)?;
        let ds = dataset.borrow()?;
        let r = ds.find_bytes(&pattern, first_rows.max(0) as u32)?;
        find_result(env, r, out)
    })
}

// SAFETY: unique JNI-mangled symbol name exported for JVM native method resolution.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_findRead<
    'l,
>(
    env: JniEnv<'l>,
    _class: JClass<'l>,
    txn: JHandle<'l, FfiReadTxn>,
    pattern: JByteArray<'l>,
    len: jint,
    first_rows: jint,
    out: JLongArray<'l>,
) -> JByteArray<'l> {
    call(env, JRef::null(), || {
        let pattern = env.read_prefix(pattern, len)?;
        env.check_out(out, 1)?;
        let t = txn.borrow()?;
        let r = t.find_bytes(&pattern, first_rows.max(0) as u32)?;
        find_result(env, r, out)
    })
}

fn cursor_next_with_limit<'l>(
    env: JniEnv<'l>,
    cursor: JHandle<'l, FfiCursor>,
    max_rows: jint,
    out: JLongArray<'l>,
    max_bytes: usize,
) -> JByteArray<'l> {
    call(env, JRef::null(), || {
        let c = cursor.borrow()?;
        env.check_out(out, 1)?;
        let array = c.next_batch_deliver(max_rows.max(0) as u32, |b| {
            let array = match env.new_bytes_with_limit(&b.batch, max_bytes) {
                Ok(array) => array,
                Err(err) => return DeliverResult::Terminal(err),
            };
            if array.is_null() {
                // Pending JVM OutOfMemoryError: keep the encoded batch staged for retry.
                return DeliverResult::Retryable(None);
            }
            if let Err(err) = env.set_outs(out, &[b.done as jlong]) {
                return DeliverResult::Retryable(Some(err));
            }
            DeliverResult::Delivered(array)
        })?;
        Ok(array.unwrap_or(JRef::null()))
    })
}

/// The next batch of a cursor; `out[0]` is 1 when no quads follow it.
/// Validates `out` before advancing, keeps the encoded batch staged on transient JNI
/// failures (rejecting incompatible smaller retry row limits before delivery), and
/// transitions the cursor into a terminal error state releasing its buffer if the encoded
/// batch permanently exceeds JNI's `byte[]` length limit.
// SAFETY: unique JNI-mangled symbol name exported for JVM native method resolution.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_cursorNext<
    'l,
>(
    env: JniEnv<'l>,
    _class: JClass<'l>,
    cursor: JHandle<'l, FfiCursor>,
    max_rows: jint,
    out: JLongArray<'l>,
) -> JByteArray<'l> {
    cursor_next_with_limit(env, cursor, max_rows, out, MAX_JVM_BYTE_ARRAY_LEN)
}

// SAFETY: unique JNI-mangled symbol name exported for JVM native method resolution.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_prepareHead(
    env: JniEnv<'_>,
    _class: JClass<'_>,
    dataset: JHandle<'_, FfiDataset>,
    text: JByteArray<'_>,
    options: JByteArray<'_>,
) -> OwnedHandle<FfiQuery> {
    call(env, OwnedHandle::null(), || {
        let text = utf8(env.read_bytes(text)?)?;
        let opts = query_opts(&env.read_bytes(options)?)?;
        let ds = dataset.borrow()?;
        Ok(OwnedHandle::new(ds.prepare_query(text, opts)?))
    })
}

// SAFETY: unique JNI-mangled symbol name exported for JVM native method resolution.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_prepareRead(
    env: JniEnv<'_>,
    _class: JClass<'_>,
    txn: JHandle<'_, FfiReadTxn>,
    text: JByteArray<'_>,
    options: JByteArray<'_>,
) -> OwnedHandle<FfiQuery> {
    call(env, OwnedHandle::null(), || {
        let text = utf8(env.read_bytes(text)?)?;
        let opts = query_opts(&env.read_bytes(options)?)?;
        let t = txn.borrow()?;
        Ok(OwnedHandle::new(t.prepare_query(text, opts)?))
    })
}

/// `FfiQuery::execute_with`, its `Execution` in UniFFI's serialization of the record.
// SAFETY: unique JNI-mangled symbol name exported for JVM native method resolution.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_execute<
    'l,
>(
    env: JniEnv<'l>,
    _class: JClass<'l>,
    query: JHandle<'l, FfiQuery>,
    first_rows: jint,
    auto: jboolean,
) -> JByteArray<'l> {
    call(env, JRef::null(), || {
        let q = query.borrow()?;
        let mut delivery = q.execute_with(first_rows.max(0) as u32, auto)?;
        let size = delivery.wire_bytes();
        delivery.cover_copy(size).inspect_err(|_| q.release())?;
        let mut buf = Vec::with_capacity(size);
        <Execution as Lower<UniFfiTag>>::write(delivery.payload, &mut buf);
        // The remaining field of delivery holds the reservation through new_bytes.
        env.new_bytes(&buf)
    })
}

/// The slots of the `long[]` that [`executeTimed`] fills.
const EXEC_OUT: usize = 8;

/// The index of a query kind, the order of `FfiQueryKind`'s variants, which the Kotlin
/// side reads with `FfiQueryKind.entries`.
fn kind_index(kind: FfiQueryKind) -> jlong {
    match kind {
        FfiQueryKind::Select => 0,
        FfiQueryKind::Ask => 1,
        FfiQueryKind::Construct => 2,
        FfiQueryKind::Describe => 3,
    }
}

/// The variables of a SELECT as the Kotlin side reads them: each one's length in UTF-8
/// bytes as a little-endian `u32`, then its bytes.
fn encode_variables(vars: &[String]) -> Vec<u8> {
    let mut out = Vec::with_capacity(vars.iter().map(|v| v.len() + 4).sum());
    for v in vars {
        out.extend_from_slice(&(v.len() as u32).to_le_bytes());
        out.extend_from_slice(v.as_bytes());
    }
    out
}

/// `FfiQuery::execute_with_timed` without serializing the record: the first batch is the
/// returned array, the one copy of its bytes, and the scalars go to `out`, which holds
/// at least [`EXEC_OUT`] slots: the kind (`FfiQueryKind`'s variant index), the ASK
/// answer, `done` (1 or 0), the native nanoseconds, and the parse, plan, execution and
/// total milliseconds as `f64` bits. A SELECT's variables go to `vars[0]` as a `byte[]`
/// of [`encode_variables`], and other kinds leave `vars` alone. `out` and `vars` are
/// checked before the query runs.
///
/// [`executeTimed`]: Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_executeTimed
// SAFETY: unique JNI-mangled symbol name exported for JVM native method resolution.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_executeTimed<
    'l,
>(
    env: JniEnv<'l>,
    _class: JClass<'l>,
    query: JHandle<'l, FfiQuery>,
    first_rows: jint,
    auto: jboolean,
    out: JLongArray<'l>,
    vars: JObjectArray<'l>,
) -> JByteArray<'l> {
    call(env, JRef::null(), || {
        env.check_out(out, EXEC_OUT as jsize)?;
        env.check_out(vars, 1)?;
        let q = query.borrow()?;
        let mut te = q.execute_with_timed(first_rows.max(0) as u32, auto)?;
        te.cover_copy(te.execution.variable_bytes())
            .inspect_err(|_| q.release())?;
        let e = &te.execution;
        let array = env.new_bytes(&e.batch)?;
        if array.is_null() {
            // the pending OutOfMemoryError reaches Java
            return Ok(JRef::null());
        }
        if e.kind == FfiQueryKind::Select {
            let names = env.new_bytes(&encode_variables(&e.variables))?;
            if names.is_null() {
                return Ok(JRef::null());
            }
            env.set_object(vars, names)?;
        }
        let t = &e.timing;
        let values: [jlong; EXEC_OUT] = [
            kind_index(e.kind),
            e.boolean as jlong,
            e.done as jlong,
            te.native_nanos.min(i64::MAX as u64) as jlong,
            t.parse_ms.to_bits() as jlong,
            t.plan_ms.to_bits() as jlong,
            t.exec_ms.to_bits() as jlong,
            t.total_ms.to_bits() as jlong,
        ];
        env.set_outs(out, &values)?;
        Ok(array)
    })
}

/// A batch of a prepared query or a SELECT cursor, with `done` in `out[0]` and the native
/// nanoseconds the object has gathered since they were last taken in `out[1]`.
fn timed_batch<'l>(
    env: JniEnv<'l>,
    b: crate::Delivery<Batch>,
    nanos: u64,
    out: JLongArray<'l>,
) -> FfiResult<JByteArray<'l>> {
    let array = env.new_bytes(&b.batch)?;
    if array.is_null() {
        return Ok(JRef::null());
    }
    let values = [b.done as jlong, nanos.min(i64::MAX as u64) as jlong];
    env.set_outs(out, &values)?;
    Ok(array)
}

/// Later query batches normally fit the caller's reusable direct scratch.
/// An oversized row is delivered through the existing array path in the
/// same call. A query batch, unlike a find frame, cannot be pulled twice.
// SAFETY: unique JNI-mangled symbol.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_queryDirect<
    'l,
>(
    env: JniEnv<'l>,
    _class: JClass<'l>,
    query: JHandle<'l, FfiQuery>,
    cursor: JHandle<'l, FfiSelectCursor>,
    rows: jint,
    buffer: JByteBuffer<'l>,
    out: JLongArray<'l>,
) -> JByteArray<'l> {
    call(env, JRef::null(), || {
        env.check_out(out, 3)?;
        if buffer.is_null() {
            return Err(FfiError::new(
                ErrorKind::Malformed,
                "null direct query buffer",
            ));
        }
        let buffer = env.direct_buffer(buffer);
        let rows = rows.max(0) as u32;
        let (batch, nanos) = if !cursor.is_null() {
            let c = cursor.borrow()?;
            (c.next_batch(rows)?, c.take_native_nanos())
        } else {
            let q = query.borrow()?;
            (q.next_batch(rows)?, q.take_native_nanos())
        };
        if !buffer.is_some_and(|mut b| b.write(&batch.batch)) {
            return timed_batch(env, batch, nanos, out);
        }
        env.set_outs(
            out,
            &[
                batch.done as jlong,
                nanos.min(i64::MAX as u64) as jlong,
                batch.batch.len() as jlong,
            ],
        )?;
        Ok(JRef::null())
    })
}

/// `FfiQuery::next_batch` and `take_native_nanos` in one call: the batch, `done` in
/// `out[0]` and the nanoseconds in `out[1]`. `out` is checked before the query advances.
// SAFETY: unique JNI-mangled symbol name exported for JVM native method resolution.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_queryNextBatchTimed<
    'l,
>(
    env: JniEnv<'l>,
    _class: JClass<'l>,
    query: JHandle<'l, FfiQuery>,
    max_rows: jint,
    out: JLongArray<'l>,
) -> JByteArray<'l> {
    call(env, JRef::null(), || {
        env.check_out(out, 2)?;
        let q = query.borrow()?;
        let b = q.next_batch(max_rows.max(0) as u32)?;
        let nanos = q.take_native_nanos();
        timed_batch(env, b, nanos, out)
    })
}

/// `FfiSelectCursor::next_batch` and `take_native_nanos` in one call, as
/// `queryNextBatchTimed` for a prepared query.
// SAFETY: unique JNI-mangled symbol name exported for JVM native method resolution.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_selectCursorNextBatchTimed<
    'l,
>(
    env: JniEnv<'l>,
    _class: JClass<'l>,
    cursor: JHandle<'l, FfiSelectCursor>,
    max_rows: jint,
    out: JLongArray<'l>,
) -> JByteArray<'l> {
    call(env, JRef::null(), || {
        env.check_out(out, 2)?;
        let c = cursor.borrow()?;
        let b = c.next_batch(max_rows.max(0) as u32)?;
        let nanos = c.take_native_nanos();
        timed_batch(env, b, nanos, out)
    })
}

/// `FfiWriteTxn::apply` on the first `len` bytes of `batch`, the Kotlin writer's own
/// buffer, with the numbers inserted and deleted in `out[0]` and `out[1]`.
// SAFETY: unique JNI-mangled symbol name exported for JVM native method resolution.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_writeApply(
    env: JniEnv<'_>,
    _class: JClass<'_>,
    txn: JHandle<'_, FfiWriteTxn>,
    batch: JByteArray<'_>,
    len: jint,
    out: JLongArray<'_>,
) {
    call(env, (), || {
        env.check_out(out, 2)?;
        let batch = env.read_prefix(batch, len)?;
        let w = txn.borrow()?;
        let stats = w.apply_bytes(&batch)?;
        let values = [
            stats.inserted.min(i64::MAX as u64) as jlong,
            stats.deleted.min(i64::MAX as u64) as jlong,
        ];
        env.set_outs(out, &values)
    })
}

// SAFETY: unique JNI-mangled symbol name exported for JVM native method resolution.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_freeReadTxnNative(
    env: JniEnv<'_>,
    _class: JClass<'_>,
    txn: OwnedHandle<FfiReadTxn>,
) {
    call(env, (), || {
        if let Some(owner) = txn.take()? {
            FfiReadTxn::recycle(owner);
        }
        Ok(())
    })
}

// SAFETY: unique JNI-mangled symbol name exported for JVM native method resolution.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_freeQueryNative(
    env: JniEnv<'_>,
    _class: JClass<'_>,
    query: OwnedHandle<FfiQuery>,
) {
    call(env, (), || query.free())
}

// SAFETY: unique JNI-mangled symbol name exported for JVM native method resolution.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_freeCursorNative(
    env: JniEnv<'_>,
    _class: JClass<'_>,
    cursor: OwnedHandle<FfiCursor>,
) {
    call(env, (), || cursor.free())
}

/// A check of the failure paths: `kind` 1 fails with an error, 2 panics, and others
/// return `kind`.
// SAFETY: unique JNI-mangled symbol name exported for JVM native method resolution.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_selfTestNative(
    env: JniEnv<'_>,
    _class: JClass<'_>,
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
    use super::typed::mock_jni::{Harness, bad_handle, bad_owned_handle};
    use super::typed::{STACK_INPUT, checked_jni_len_with, fallback_throw_payload};
    use super::*;
    use std::sync::Arc;
    use uniffi::HandleAlloc;

    /// `JHandle::borrow` reads a handle as the object's address, which holds while UniFFI makes
    /// handles with `Arc::into_raw`.
    #[test]
    fn handles_are_object_addresses() {
        fn check<T: HandleAlloc<UniFfiTag>>(value: Arc<T>) {
            let address = Arc::as_ptr(&value) as usize as jlong;
            let h = OwnedHandle::new(value);
            assert_eq!(h.as_raw(), address);
            assert_eq!(
                std::ptr::from_ref(h.lend().borrow().unwrap()) as usize as jlong,
                address
            );
            h.free().unwrap();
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
            include_inferred: Some(false),
            inference: None,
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
            extensions: None,
        }
    }

    #[test]
    fn query_options_read_back() {
        let opts = QueryOpts {
            base_iri: Some("http://example.org/".into()),
            union_default_graph: Some(true),
            include_inferred: Some(false),
            inference: None,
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
            extensions: None,
        };
        let mut buf = Vec::new();
        <QueryOpts as Lower<UniFfiTag>>::write(opts, &mut buf);
        let back = query_opts(&buf).unwrap();
        assert_eq!(back.max_memory_bytes, Some(1 << 20));
        assert_eq!(back.binding_values, vec![1, 2, 3]);
        assert!(back.no_cache);
        assert!(query_opts(&buf[..3]).is_err());
    }

    #[test]
    fn throwing_payload_destructor_stays_inside_jni() {
        struct Bomb;
        impl Drop for Bomb {
            fn drop(&mut self) {
                panic!("payload destructor");
            }
        }
        let h = Harness::new();
        assert_eq!(call(h.env(), 42, || std::panic::panic_any(Bomb)), 42);
        assert_eq!(h.take_thrown_error().1, Some(FAILURE_PANIC));
    }

    #[test]
    fn zero_handle_rejected_across_all_jni_entry_points() {
        rejected_across_all_jni_entry_points(0, "null native handle");
    }

    /// UniFFI marks a handle that the foreign side made with the lowest bit, and such a
    /// value is refused without reading it.
    #[test]
    fn foreign_handle_rejected_across_all_jni_entry_points() {
        rejected_across_all_jni_entry_points(1, "foreign native handle");
        rejected_across_all_jni_entry_points(0x1001, "foreign native handle");
        rejected_across_all_jni_entry_points(-1, "foreign native handle");
    }

    fn rejected_across_all_jni_entry_points(raw: jlong, message: &str) {
        let h = Harness::new();
        let empty = h.push_bytes(&[]);
        let ask = h.push_bytes(b"ASK {}");
        let mut opts_bytes = Vec::new();
        <QueryOpts as Lower<UniFfiTag>>::write(query_opts_for_test(), &mut opts_bytes);
        let opts_arr = h.push_bytes(&opts_bytes);
        let out = h.set_long_array(1, false);

        let assert_refused = |h: &Harness, name: &str| {
            let (pending, kind, err) = h.take_thrown_error();
            assert!(pending, "{name}: expected pending exception");
            assert_eq!(kind, Some(FAILURE_ERROR), "{name}: expected FAILURE_ERROR");
            let err = err.unwrap_or_else(|| panic!("{name}: expected lifted FfiError"));
            assert_eq!(err.kind(), ErrorKind::Invalid, "{name}");
            assert!(err.to_string().contains(message), "{name}: {err:?}");
        };

        assert_eq!(
            Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_beginRead(
                h.env(),
                JRef::null(),
                bad_handle(raw)
            )
            .as_raw(),
            0
        );
        assert_refused(&h, "beginRead");

        assert!(
            !Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_hasQueryInferenceNative(
                h.env(),
                JRef::null(),
                bad_handle(raw)
            )
        );
        assert_refused(&h, "hasQueryInferenceNative");

        assert!(
            !Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_containsHead(
                h.env(),
                JRef::null(),
                bad_handle(raw),
                empty,
                0
            )
        );
        assert_refused(&h, "containsHead");

        assert!(
            !Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_containsRead(
                h.env(),
                JRef::null(),
                bad_handle(raw),
                empty,
                0
            )
        );
        assert_refused(&h, "containsRead");

        assert!(
            Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_containsAllHead(
                h.env(),
                JRef::null(),
                bad_handle(raw),
                empty
            )
            .is_null()
        );
        assert_refused(&h, "containsAllHead");

        assert!(
            Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_containsAllRead(
                h.env(),
                JRef::null(),
                bad_handle(raw),
                empty
            )
            .is_null()
        );
        assert_refused(&h, "containsAllRead");

        assert!(
            Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_findHead(
                h.env(),
                JRef::null(),
                bad_handle(raw),
                empty,
                0,
                10,
                out
            )
            .is_null()
        );
        assert_refused(&h, "findHead");

        assert!(
            Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_findRead(
                h.env(),
                JRef::null(),
                bad_handle(raw),
                empty,
                0,
                10,
                out
            )
            .is_null()
        );
        assert_refused(&h, "findRead");

        assert!(
            Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_cursorNext(
                h.env(),
                JRef::null(),
                bad_handle(raw),
                10,
                out
            )
            .is_null()
        );
        assert_refused(&h, "cursorNext");

        assert_eq!(
            Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_prepareHead(
                h.env(),
                JRef::null(),
                bad_handle(raw),
                ask,
                opts_arr
            )
            .as_raw(),
            0
        );
        assert_refused(&h, "prepareHead");

        assert_eq!(
            Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_prepareRead(
                h.env(),
                JRef::null(),
                bad_handle(raw),
                ask,
                opts_arr
            )
            .as_raw(),
            0
        );
        assert_refused(&h, "prepareRead");

        assert!(
            Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_execute(
                h.env(),
                JRef::null(),
                bad_handle(raw),
                10,
                false
            )
            .is_null()
        );
        assert_refused(&h, "execute");

        assert_eq!(
            Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_countHead(
                h.env(),
                JRef::null(),
                bad_handle(raw),
                empty,
                0
            ),
            0
        );
        assert_refused(&h, "countHead");

        assert_eq!(
            Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_countRead(
                h.env(),
                JRef::null(),
                bad_handle(raw),
                empty,
                0
            ),
            0
        );
        assert_refused(&h, "countRead");

        let out8 = h.set_long_array(8, false);
        let vars = h.object_array();
        assert!(
            Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_executeTimed(
                h.env(),
                JRef::null(),
                bad_handle(raw),
                10,
                false,
                out8,
                vars
            )
            .is_null()
        );
        assert_refused(&h, "executeTimed");

        assert!(
            Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_queryNextBatchTimed(
                h.env(),
                JRef::null(),
                bad_handle(raw),
                10,
                out8
            )
            .is_null()
        );
        assert_refused(&h, "queryNextBatchTimed");

        let array =
            Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_selectCursorNextBatchTimed(
                h.env(),
                JRef::null(),
                bad_handle(raw),
                10,
                out8,
            );
        assert!(array.is_null());
        assert_refused(&h, "selectCursorNextBatchTimed");

        Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_writeApply(
            h.env(),
            JRef::null(),
            bad_handle(raw),
            empty,
            0,
            out8,
        );
        assert_refused(&h, "writeApply");

        // these take a dataset and a transaction, and a nonzero transaction is the owner
        let dataset = || bad_handle(raw);
        let txn = || bad_handle(raw);
        assert!(
            !Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_resolveTermsNative(
                h.env(),
                JRef::null(),
                dataset(),
                txn(),
                empty,
                0,
                out8
            )
        );
        assert_refused(&h, "resolveTermsNative");
        assert_eq!(
            Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_containsTermsNative(
                h.env(),
                JRef::null(),
                dataset(),
                txn(),
                1,
                0,
                0,
                0,
                0,
                0
            ),
            -1
        );
        assert_refused(&h, "containsTermsNative");
        assert!(
            Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_executeOneShotNative(
                h.env(),
                JRef::null(),
                dataset(),
                txn(),
                empty
            )
            .is_null()
        );
        assert_refused(&h, "executeOneShotNative");
        assert!(
            Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_findNamedNative(
                h.env(),
                JRef::null(),
                dataset(),
                txn(),
                empty,
                0,
                10,
                out8
            )
            .is_null()
        );
        assert_refused(&h, "findNamedNative");

        let buffer = h.direct_buffer(64);
        assert_eq!(
            Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_cursorDirect(
                h.env(),
                JRef::null(),
                bad_handle(raw),
                10,
                buffer
            ),
            0
        );
        assert_refused(&h, "cursorDirect");
        assert!(
            Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_queryDirect(
                h.env(),
                JRef::null(),
                bad_handle(raw),
                bad_handle(raw),
                10,
                buffer,
                out8
            )
            .is_null()
        );
        assert_refused(&h, "queryDirect");
    }

    /// A clean action may give back a zero handle, which owns nothing, and a foreign one is
    /// refused instead of being freed.
    #[test]
    fn free_entry_points_accept_zero_and_refuse_foreign_handles() {
        let h = Harness::new();
        let free_all = |raw: jlong, check: &dyn Fn(&str)| {
            Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_freeReadTxnNative(
                h.env(),
                JRef::null(),
                bad_owned_handle(raw),
            );
            check("freeReadTxnNative");
            Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_freeQueryNative(
                h.env(),
                JRef::null(),
                bad_owned_handle(raw),
            );
            check("freeQueryNative");
            Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_freeCursorNative(
                h.env(),
                JRef::null(),
                bad_owned_handle(raw),
            );
            check("freeCursorNative");
        };
        free_all(0, &|name| {
            assert!(!h.take_thrown_error().0, "{name}");
        });
        free_all(1, &|name| {
            let (pending, _, err) = h.take_thrown_error();
            assert!(pending, "{name}");
            let err = err.unwrap();
            assert_eq!(err.kind(), ErrorKind::Invalid, "{name}");
            assert!(err.to_string().contains("foreign native handle"), "{name}");
        });
    }

    /// Closing consumes the owned handle, which releases the one reference it holds. The
    /// borrow checker refuses a loan that outlives it, and the Kotlin object refuses to lend
    /// a closed handle, which `JniCallsTest` covers.
    #[test]
    fn closing_an_owned_handle_releases_its_object_once() {
        let h = Harness::new();
        let ds = loaded(1);
        let query = ds
            .prepare_query("ASK {}".into(), query_opts_for_test())
            .unwrap();
        let weak = Arc::downgrade(&query);
        let owned = OwnedHandle::new(query);
        assert!(owned.lend().borrow().is_ok());
        assert_eq!(weak.strong_count(), 1, "a loan takes no reference");
        Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_freeQueryNative(
            h.env(),
            JRef::null(),
            owned,
        );
        assert!(!h.take_thrown_error().0);
        assert_eq!(weak.strong_count(), 0);
    }

    /// `cursorDirect` copies a batch into the buffer when it fits, and otherwise leaves it
    /// staged for `cursorNext`.
    #[test]
    fn cursor_direct_writes_only_a_batch_that_fits() {
        let ds = loaded(3);
        let expected = ds.find(vec![0, 0, 0, 0], 1).unwrap().cursor.unwrap();
        let expected = expected.next_batch(1).unwrap().batch;
        let h = Harness::new();
        let c = OwnedHandle::new(ds.find(vec![0, 0, 0, 0], 1).unwrap().cursor.unwrap());

        let small = h.direct_buffer(expected.len() - 1);
        assert_eq!(
            Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_cursorDirect(
                h.env(),
                JRef::null(),
                c.lend(),
                1,
                small
            ),
            0
        );
        assert!(!h.take_thrown_error().0);
        assert!(h.direct_bytes(small).iter().all(|&b| b == 0));

        let exact = h.direct_buffer(expected.len());
        assert_eq!(
            Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_cursorDirect(
                h.env(),
                JRef::null(),
                c.lend(),
                1,
                exact
            ),
            (expected.len() as jlong) << 1
        );
        assert_eq!(h.direct_bytes(exact), expected);
        c.free().unwrap();
    }

    /// A lease keeps its own memory when the harness makes another buffer, and when another
    /// harness starts on the thread.
    #[test]
    fn a_direct_buffer_lease_outlives_later_buffers_and_harnesses() {
        let h = Harness::new();
        let first = h.direct_buffer(4);
        let mut lease = h.env().direct_buffer(first).unwrap();
        let second = h.direct_buffer(8);
        assert!(lease.write(&[1, 2]));
        let other = Harness::new();
        let third = other.direct_buffer(8);
        assert!(lease.write(&[3]));
        assert!(!lease.write(&[0; 5]), "the lease keeps its own capacity");
        assert_eq!(h.direct_bytes(first), [3, 2, 0, 0]);
        assert_eq!(h.direct_bytes(second), [0; 8]);
        assert_eq!(other.direct_bytes(third), [0; 8]);
    }

    /// `queryDirect` copies a batch into the buffer with its length in `out[2]`, and returns
    /// one that does not fit as an array.
    #[test]
    fn query_direct_falls_back_to_an_array() {
        let ds = loaded(3);
        let prepare = || {
            let q = ds
                .prepare_query(
                    "SELECT ?s { ?s <http://e/p> ?o } ORDER BY ?s".into(),
                    query_opts_for_test(),
                )
                .unwrap();
            q.execute_with_timed(1, false).unwrap();
            q
        };
        let expected = prepare().next_batch(1).unwrap().batch.clone();
        let h = Harness::new();
        let out = h.set_long_array(3, false);
        for fits in [true, false] {
            let q = OwnedHandle::new(prepare());
            let buffer = h.direct_buffer(expected.len() - usize::from(!fits));
            let array = Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_queryDirect(
                h.env(),
                JRef::null(),
                q.lend(),
                bad_handle(0),
                1,
                buffer,
                out,
            );
            let (pending, _, err) = h.take_thrown_error();
            assert!(!pending, "{err:?}");
            assert_eq!(array.is_null(), fits);
            if fits {
                assert_eq!(h.direct_bytes(buffer), expected);
                assert_eq!(h.long_out()[2], expected.len() as jlong);
            } else {
                assert_eq!(h.bytes_of(array), expected);
                assert!(h.direct_bytes(buffer).iter().all(|&b| b == 0));
            }
            q.free().unwrap();
        }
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
        let h = Harness::new();
        let (r, weak) = make_find();
        let res = call(h.env(), JRef::null(), || {
            find_result(h.env(), r, JRef::null())
        });
        assert!(res.is_null());
        assert_eq!(weak.strong_count(), 0, "cursor leaked on null out array");
        let (pending, kind, _) = h.take_thrown_error();
        assert!(pending && kind == Some(FAILURE_ERROR));

        // 2. Zero-length `out` array: must refuse cleanly and drop the cursor.
        let out_short = h.set_long_array(0, false);
        let (r, weak) = make_find();
        let res = call(h.env(), JRef::null(), || find_result(h.env(), r, out_short));
        assert!(res.is_null());
        assert_eq!(weak.strong_count(), 0, "cursor leaked on short out array");
        let (pending, kind, _) = h.take_thrown_error();
        assert!(pending && kind == Some(FAILURE_ERROR));

        // 3. `SetLongArrayRegion` leaves a JVM exception pending: must drop the cursor
        //    and preserve the pending exception.
        let out_fail = h.set_long_array(1, true);
        let (r, weak) = make_find();
        let res = call(h.env(), JRef::null(), || find_result(h.env(), r, out_fail));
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
        let h = Harness::new();
        let c1 = OwnedHandle::new(ds.find(vec![0, 0, 0, 0], 1).unwrap().cursor.unwrap());
        let short_out = h.set_long_array(0, false);
        assert!(
            Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_cursorNext(
                h.env(),
                JRef::null(),
                c1.lend(),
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
            JRef::null(),
            c1.lend(),
            1,
            ok_out,
        );
        assert!(!arr2.is_null());
        assert_eq!(h.bytes_of(arr2), ref_b2.batch);
        assert_eq!(h.last_long_out(), Some(0));
        let arr3 = Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_cursorNext(
            h.env(),
            JRef::null(),
            c1.lend(),
            1,
            ok_out,
        );
        assert!(!arr3.is_null());
        assert_eq!(h.bytes_of(arr3), ref_b3.batch);
        assert_eq!(h.last_long_out(), Some(1));
        c1.free().unwrap();

        // 2. `NewByteArray` OOM stages batch 2; retry delivers the exact staged batch 2 and 3.
        let h = Harness::new();
        let c2 = OwnedHandle::new(ds.find(vec![0, 0, 0, 0], 1).unwrap().cursor.unwrap());
        let ok_out = h.set_long_array(1, false);
        h.set_fail_new_byte_array(true);
        assert!(
            Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_cursorNext(
                h.env(),
                JRef::null(),
                c2.lend(),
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
            JRef::null(),
            c2.lend(),
            1,
            ok_out,
        );
        assert!(!arr2.is_null());
        assert_eq!(h.bytes_of(arr2), ref_b2.batch);
        assert_eq!(h.last_long_out(), Some(0));
        let arr3 = Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_cursorNext(
            h.env(),
            JRef::null(),
            c2.lend(),
            1,
            ok_out,
        );
        assert!(!arr3.is_null());
        assert_eq!(h.bytes_of(arr3), ref_b3.batch);
        assert_eq!(h.last_long_out(), Some(1));
        c2.free().unwrap();

        // 3. `SetLongArrayRegion` exception stages batch 2; retry delivers exact batch 2 and 3.
        let h = Harness::new();
        let c3 = OwnedHandle::new(ds.find(vec![0, 0, 0, 0], 1).unwrap().cursor.unwrap());
        let fail_out = h.set_long_array(1, true);
        assert!(
            Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_cursorNext(
                h.env(),
                JRef::null(),
                c3.lend(),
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
            JRef::null(),
            c3.lend(),
            1,
            ok_out,
        );
        assert!(!arr2.is_null());
        assert_eq!(h.bytes_of(arr2), ref_b2.batch);
        assert_eq!(h.last_long_out(), Some(0));
        let arr3 = Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_cursorNext(
            h.env(),
            JRef::null(),
            c3.lend(),
            1,
            ok_out,
        );
        assert!(!arr3.is_null());
        assert_eq!(h.bytes_of(arr3), ref_b3.batch);
        assert_eq!(h.last_long_out(), Some(1));
        c3.free().unwrap();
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

        let h = Harness::new();
        let c = OwnedHandle::new(ds.find(vec![0, 0, 0, 0], 1).unwrap().cursor.unwrap());
        let ok_out = h.set_long_array(1, false);

        // Stage a 2-row batch via transient NewByteArray OOM.
        h.set_fail_new_byte_array(true);
        assert!(
            Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_cursorNext(
                h.env(),
                JRef::null(),
                c.lend(),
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
                JRef::null(),
                c.lend(),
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
            JRef::null(),
            c.lend(),
            2,
            ok_out,
        );
        assert!(!arr.is_null());
        assert_eq!(h.bytes_of(arr), ref_two.batch);
        assert_eq!(h.last_long_out(), Some(1));
        c.free().unwrap();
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

        let h = Harness::new();
        let cursor_arc = ds.find(vec![0, 0, 0, 0], 1).unwrap().cursor.unwrap();
        let c = OwnedHandle::new(cursor_arc.clone());
        let ok_out = h.set_long_array(1, false);

        // Inject a small JNI byte-array limit so the encoded batch hits the permanent
        // size refusal path.
        assert!(cursor_next_with_limit(h.env(), c.lend(), 2, ok_out, 8).is_null());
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
                JRef::null(),
                c.lend(),
                1,
                ok_out
            )
            .is_null()
        );
        let (pending, kind, err) = h.take_thrown_error();
        assert!(pending && kind == Some(FAILURE_ERROR));
        assert_eq!(err.unwrap().kind(), ErrorKind::Other);

        c.free().unwrap();
    }

    /// The rows of a batch of `cols` columns, read from its end: the cells, preceded by
    /// the row count and the column count.
    fn batch_rows(b: &[u8], cols: usize) -> usize {
        (0..)
            .find(|&r| {
                let Some(at) = b.len().checked_sub(r * cols * 4 + 6) else {
                    panic!("no row count fits the batch")
                };
                u32::from_le_bytes(b[at..at + 4].try_into().unwrap()) as usize == r
                    && u16::from_le_bytes(b[at + 4..at + 6].try_into().unwrap()) as usize == cols
            })
            .unwrap()
    }

    fn loaded(n: usize) -> Arc<FfiDataset> {
        let ds = FfiDataset::memory(crate::DatasetOptions {
            blank_node_labels: crate::BlankNodeMode::Dataset,
            read_only: false,
            term_cache_size: 1000,
        });
        let mut nt = String::new();
        for i in 0..n {
            nt.push_str(&format!("<http://e/s{i}> <http://e/p> \"v{i}\" .\n"));
        }
        ds.load_bytes(nt.into_bytes(), "nt".into(), None, None)
            .unwrap();
        ds
    }

    /// `executeTimed` returns the first batch as the one array, the scalars in `out` and a
    /// SELECT's variables in `vars[0]`, as the UniFFI record has them, and
    /// `queryNextBatchTimed` reads the later batches with `done` and the native time.
    #[test]
    fn execute_timed_and_query_batches_through_jni() {
        let ds = loaded(20);
        let text = "SELECT ?s ?o WHERE { ?s <http://e/p> ?o } ORDER BY ?s";
        let reference = ds
            .prepare_query(text.into(), query_opts_for_test())
            .unwrap();
        let expected = reference.execute_with_timed(2, false).unwrap();
        let mut expected_batches = vec![expected.execution.batch.clone()];
        loop {
            let b = reference.next_batch(3).unwrap();
            expected_batches.push(b.batch.clone());
            if b.done {
                break;
            }
        }

        let h = Harness::new();
        let q = ds
            .prepare_query(text.into(), query_opts_for_test())
            .unwrap();
        let qh = OwnedHandle::new(q);
        let out = h.set_long_array(8, false);
        let vars = h.object_array();
        let first = Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_executeTimed(
            h.env(),
            JRef::null(),
            qh.lend(),
            2,
            false,
            out,
            vars,
        );
        assert!(!first.is_null(), "{:?}", h.take_thrown_error());
        let mut batches = vec![h.bytes_of(first)];
        let o = h.long_out();
        assert_eq!(o[0], 0, "SELECT");
        assert_eq!(o[1], 0, "no ASK answer");
        assert_eq!(o[2], 0, "rows follow");
        assert!(o[3] > 0, "native nanos");
        let t = &expected.execution.timing;
        assert!(f64::from_bits(o[7] as u64) >= 0.0);
        assert_eq!(t.parse_ms >= 0.0, f64::from_bits(o[4] as u64) >= 0.0);
        let names = h.bytes_of(h.take_object_out().expect("the variables"));
        assert_eq!(names, encode_variables(&["s".into(), "o".into()]));

        let out2 = h.set_long_array(2, false);
        loop {
            let b =
                Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_queryNextBatchTimed(
                    h.env(),
                    JRef::null(),
                    qh.lend(),
                    3,
                    out2,
                );
            assert!(!b.is_null(), "{:?}", h.take_thrown_error());
            batches.push(h.bytes_of(b));
            let o = h.long_out();
            assert!(o[1] >= 0);
            if o[0] != 0 {
                break;
            }
        }
        assert_eq!(batches, expected_batches);
        assert_eq!(batches.iter().map(|b| batch_rows(b, 2)).sum::<usize>(), 20);

        // an ASK has no variables and leaves `vars` alone
        let ask = OwnedHandle::new(
            ds.prepare_query("ASK { ?s ?p ?o }".into(), query_opts_for_test())
                .unwrap(),
        );
        let out = h.set_long_array(8, false);
        let b = Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_executeTimed(
            h.env(),
            JRef::null(),
            ask.lend(),
            2,
            false,
            out,
            vars,
        );
        assert!(!b.is_null());
        let o = h.long_out();
        assert_eq!((o[0], o[1], o[2]), (1, 1, 1));
        assert!(h.take_object_out().is_none());

        // a short `out` is refused before the query runs
        let short = h.set_long_array(7, false);
        assert!(
            Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_executeTimed(
                h.env(),
                JRef::null(),
                ask.lend(),
                2,
                false,
                short,
                vars,
            )
            .is_null()
        );
        let (pending, _, err) = h.take_thrown_error();
        assert!(pending);
        assert_eq!(err.unwrap().kind(), ErrorKind::Malformed);
        qh.free().unwrap();
        ask.free().unwrap();
    }

    #[test]
    fn select_credit_lasts_through_jni_delivery_and_allocation_failure() {
        let ds = crate::tests::oversized_select_dataset();
        for fail in [false, true] {
            let q = ds
                .prepare_query("SELECT ?o { ?s ?p ?o }".into(), query_opts_for_test())
                .unwrap();
            let c = q.open_cursor(8, 1 << 20, true).unwrap();
            let meter = c.memory_meter();
            let batch = c.next_batch(8).unwrap();
            assert!(batch.batch.len() > 2 << 20);
            let capacity = batch.batch.capacity() as u64;
            assert_eq!(batch.credit.as_ref().unwrap().bytes(), capacity);
            let before = meter.live_bytes();
            let h = Harness::new();
            h.set_fail_new_byte_array(fail);
            let out = h.set_long_array(2, false);
            let bytes = timed_batch(h.env(), batch, 0, out).unwrap();
            assert_eq!(bytes.is_null(), fail);
            assert_eq!(meter.live_bytes() + capacity, before);
        }
    }

    /// `selectCursorNextBatchTimed` reads every row of a SELECT cursor, with `done` on the
    /// last batch.
    #[test]
    fn select_cursor_batches_through_jni() {
        let ds = loaded(30);
        let q = ds
            .prepare_query(
                "SELECT ?s WHERE { ?s <http://e/p> ?o }".into(),
                query_opts_for_test(),
            )
            .unwrap();
        let c = q.open_cursor(4, 1 << 20, true).unwrap();
        let ch = OwnedHandle::new(c);
        let h = Harness::new();
        let out = h.set_long_array(2, false);
        let mut rows = 0;
        let mut calls = 0;
        loop {
            let b = Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_selectCursorNextBatchTimed(
                h.env(),
                JRef::null(),
                ch.lend(),
                7,
                out,
            );
            assert!(!b.is_null(), "{:?}", h.take_thrown_error());
            rows += batch_rows(&h.bytes_of(b), 1);
            calls += 1;
            let o = h.long_out();
            assert!(o[1] >= 0);
            if o[0] != 0 {
                break;
            }
            assert!(calls < 100);
        }
        assert_eq!(rows, 30);
        assert!(calls > 1);
        ch.free().unwrap();
    }

    /// `writeApply` applies the first `len` bytes of the array, small or large, and
    /// `countHead` and `containsHead` read only their pattern's bytes.
    #[test]
    fn write_apply_and_count_read_a_prefix_of_the_array() {
        use crate::encode::{DEFAULT_GRAPH, NONE, OP_ADD, write_term};
        use oxrdf::{Literal, NamedNode, Term};
        let ds = loaded(0);
        let iri = |s: &str| -> Term { NamedNode::new_unchecked(format!("http://e/{s}")).into() };
        let mut batch = Vec::new();
        for i in 0..64 {
            batch.push(OP_ADD);
            batch.push(DEFAULT_GRAPH);
            for t in [
                iri(&format!("s{}", i % 8)),
                iri("p"),
                Literal::from(i).into(),
            ] {
                write_term(&mut batch, &t, &|_| None);
            }
        }
        assert!(batch.len() > STACK_INPUT);
        let h = Harness::new();
        let w = ds.begin_write(None, true).unwrap().unwrap();
        let wh = OwnedHandle::new(w.clone());
        let out = h.set_long_array(2, false);
        // trailing bytes past `len` are not read
        let mut padded = batch.clone();
        padded.extend_from_slice(&[0xff; 9]);
        let arr = h.push_bytes(&padded);
        Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_writeApply(
            h.env(),
            JRef::null(),
            wh.lend(),
            arr,
            batch.len() as jint,
            out,
        );
        let (pending, _, err) = h.take_thrown_error();
        assert!(!pending, "{err:?}");
        assert_eq!(h.long_out(), vec![64, 0]);
        // a length past the array's end is refused before anything is read
        Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_writeApply(
            h.env(),
            JRef::null(),
            wh.lend(),
            arr,
            padded.len() as jint + 1,
            out,
        );
        let (pending, _, err) = h.take_thrown_error();
        assert!(pending);
        assert_eq!(err.unwrap().kind(), ErrorKind::Malformed);
        wh.free().unwrap();
        w.commit().unwrap();

        let dsh = OwnedHandle::new(ds.clone());
        let mut pattern = vec![NONE];
        write_term(&mut pattern, &iri("s3"), &|_| None);
        pattern.extend_from_slice(&[NONE, NONE]);
        let len = pattern.len() as jint;
        pattern.extend_from_slice(&[0xff; 4]);
        let pat = h.push_bytes(&pattern);
        assert_eq!(
            Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_countHead(
                h.env(),
                JRef::null(),
                dsh.lend(),
                pat,
                len,
            ),
            8
        );
        assert!(
            Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_containsHead(
                h.env(),
                JRef::null(),
                dsh.lend(),
                pat,
                len,
            )
        );
        let (pending, _, err) = h.take_thrown_error();
        assert!(!pending, "{err:?}");
        assert_eq!(
            Java_io_github_kclejeune_sparkles_jena_internal_ffi_SparklesJni_countHead(
                h.env(),
                JRef::null(),
                dsh.lend(),
                pat,
                -1,
            ),
            0
        );
        assert!(h.take_thrown_error().0);
        dsh.free().unwrap();
    }
}

//! Typed wrappers of what the JVM passes to a native method and what one returns.
//!
//! Every wrapper is `#[repr(transparent)]` over the raw JNI type, so an entry point whose
//! signature names them has the ABI that the JVM calls. Their fields are private to this
//! module and no safe function makes one from an arbitrary address, so holding a wrapper is
//! the proof that its raw value is valid. The JVM is the only other source of them. It
//! passes them as the arguments of the `external` functions of `SparklesJni.kt`, whose
//! declarations fix the class of each reference, and the Kotlin side owes these guarantees:
//!
//! - A handle is zero or one that UniFFI made for the wrapper's type. The Kotlin object
//!   that owns a borrowed handle holds its UniFFI call counter and stays strongly reachable
//!   through `Reference.reachabilityFence` until the native call returns
//!   (`uniffiBorrowHandle`), so neither `close()` nor its `Cleaner` frees the object.
//! - An owned handle is passed once, by the clean action, after every borrow has ended.
//! - A direct buffer is writable and leased to one native call at a time.
//!
//! The lifetime `'l` of a wrapper is that of the native call. An entry point is generic over
//! it, so nothing that borrows from the call can be kept past its return.

use crate::UniFfiTag;
use crate::error::{ErrorKind, FfiError, FfiResult};
use jni_sys::{
    JNIEnv, JNINativeInterface__1_6, jbyte, jclass, jint, jlong, jobject, jsize, jvalue,
};
use std::marker::PhantomData;
use std::ptr::null_mut;
use std::sync::Arc;
use uniffi::{Handle, HandleAlloc, Lower};

/// What the failure's `kind` says its bytes hold.
pub const FAILURE_ERROR: jint = 0;
pub const FAILURE_PANIC: jint = 1;

/// The JVM's environment for the current native call.
///
/// Invariant: `raw` is the valid, non-null `JNIEnv` pointer of the current thread for `'l`.
/// The raw pointer keeps the type off other threads.
#[repr(transparent)]
#[derive(Clone, Copy)]
pub struct JniEnv<'l> {
    raw: *mut JNIEnv,
    call: PhantomData<&'l JNIEnv>,
}

/// A local reference to a Java object of the kind `K`, or null.
///
/// Invariant: `raw` is null or a local reference to an object of the kind `K` that is valid
/// for `'l` on the current thread.
#[repr(transparent)]
pub struct JRef<'l, K> {
    raw: jobject,
    kind: PhantomData<(&'l (), K)>,
}

// Implemented by hand, since a derive would ask for `K: Copy`, which generic code over the
// kinds does not have. `K` is only a marker.
impl<K> Clone for JRef<'_, K> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<K> Copy for JRef<'_, K> {}

/// The kinds of Java object that the entry points take and return.
pub enum Class {}
pub enum ByteArray {}
pub enum LongArray {}
pub enum ObjectArray {}
pub enum ByteBuffer {}

pub type JClass<'l> = JRef<'l, Class>;
pub type JByteArray<'l> = JRef<'l, ByteArray>;
pub type JLongArray<'l> = JRef<'l, LongArray>;
pub type JObjectArray<'l> = JRef<'l, ObjectArray>;
pub type JByteBuffer<'l> = JRef<'l, ByteBuffer>;

impl<K> JRef<'_, K> {
    /// Java's `null`, which is a valid reference of every kind.
    pub fn null() -> Self {
        Self {
            raw: null_mut(),
            kind: PhantomData,
        }
    }

    pub fn is_null(self) -> bool {
        self.raw.is_null()
    }
}

/// The kinds that are Java arrays, with the errors for one that cannot be used.
pub trait ArrayKind {
    const NULL: &'static str;
    const UNINSPECTED: &'static str;
}

impl ArrayKind for ByteArray {
    const NULL: &'static str = "a null byte array";
    const UNINSPECTED: &'static str = "a byte array could not be inspected";
}

impl ArrayKind for LongArray {
    const NULL: &'static str = "a null output array";
    const UNINSPECTED: &'static str = "an output array could not be inspected";
}

impl ArrayKind for ObjectArray {
    const NULL: &'static str = "a null output array";
    const UNINSPECTED: &'static str = "an output array could not be inspected";
}

/// The address that a handle holds. A zero handle is refused, and so is a foreign one, which
/// UniFFI marks with the lowest bit, and any other address that no `Arc<T>` can have. A
/// closed handle is not recognizable here. The Kotlin object refuses to lend one, as the
/// module documentation describes.
fn handle_address<T>(raw: jlong) -> FfiResult<*const T> {
    if raw == 0 {
        return Err(FfiError::new(ErrorKind::Invalid, "null native handle"));
    }
    let address = raw as u64 as usize as *const T;
    if Handle::from_raw_unchecked(raw as u64).is_foreign() || !address.is_aligned() {
        return Err(FfiError::new(ErrorKind::Invalid, "foreign native handle"));
    }
    Ok(address)
}

/// The handle of an object that a Kotlin object owns and lends to the call.
///
/// Invariant: `raw` is a value that [`handle_address`] refuses, or a handle that UniFFI made
/// for a `T` with `Arc::into_raw` and that is not freed during `'l`.
#[repr(transparent)]
pub struct JHandle<'l, T> {
    raw: jlong,
    object: PhantomData<&'l T>,
}

impl<'l, T> JHandle<'l, T> {
    pub fn is_null(&self) -> bool {
        self.raw == 0
    }

    /// The object behind the handle. A zero or foreign handle is refused.
    pub fn borrow(self) -> FfiResult<&'l T> {
        let address = handle_address::<T>(self.raw)?;
        // SAFETY: `handle_address` accepted the value, so by the type's invariant it is the
        // address of a `T` that an `Arc` keeps alive for `'l`.
        Ok(unsafe { &*address })
    }
}

/// A handle that owns its object: one that a call returns for the Kotlin side to wrap in the
/// generated class, or one that a clean action gives back. Dropping it leaves the object
/// alive, since returning it to the JVM is what hands the object over.
///
/// Invariant: `raw` is a value that [`handle_address`] refuses, or a live handle that UniFFI
/// made for a `T` and whose reference count this value owns.
#[repr(transparent)]
#[must_use = "dropping an owned handle leaks its object"]
pub struct OwnedHandle<T> {
    raw: jlong,
    object: PhantomData<Arc<T>>,
}

impl<T: HandleAlloc<UniFfiTag>> OwnedHandle<T> {
    /// A new object as a UniFFI handle.
    pub fn new(value: Arc<T>) -> Self {
        Self {
            raw: T::new_handle(value).as_raw() as jlong,
            object: PhantomData,
        }
    }

    pub fn null() -> Self {
        Self {
            raw: 0,
            object: PhantomData,
        }
    }

    /// The handle's value, for an output slot.
    pub fn as_raw(&self) -> jlong {
        self.raw
    }

    /// The object, or `None` for a zero handle. A foreign handle is refused.
    pub fn take(self) -> FfiResult<Option<Arc<T>>> {
        if self.raw == 0 {
            return Ok(None);
        }
        handle_address::<T>(self.raw)?;
        // SAFETY: `handle_address` accepted the value, so by the type's invariant it is a live
        // UniFFI handle for a `T`, and `self` is consumed with the reference it owns.
        Ok(Some(unsafe {
            T::consume_handle(Handle::from_raw_unchecked(self.raw as u64))
        }))
    }

    /// Free the object, as UniFFI's `free` function does. A zero handle has none.
    pub fn free(self) -> FfiResult<()> {
        self.take().map(drop)
    }

    /// The handle as the Kotlin object that wraps it lends it.
    #[cfg(test)]
    pub fn lend(&self) -> JHandle<'_, T> {
        JHandle {
            raw: self.raw,
            object: PhantomData,
        }
    }
}

/// The memory of a direct `ByteBuffer`.
///
/// Invariant: `address` is non-null and valid for writes of `capacity` bytes for `'l`.
/// Only this call accesses those bytes during `'l`, and it never forms a reference to them.
pub struct DirectBuffer<'l> {
    address: *mut u8,
    capacity: usize,
    lease: PhantomData<&'l mut [u8]>,
}

impl DirectBuffer<'_> {
    /// Copy `bytes` to the start of the buffer. Returns false without writing when they do
    /// not fit, or when their length does not fit the `int` that reports it to Java.
    pub fn write(&mut self, bytes: &[u8]) -> bool {
        if bytes.len() > self.capacity || bytes.len() > i32::MAX as usize {
            return false;
        }
        // SAFETY: the buffer holds at least `bytes.len()` writable bytes, and `bytes` does not
        // overlap it, since no reference to its memory is ever formed. Byte copies need no
        // alignment.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), self.address, bytes.len()) };
        true
    }
}

/// The largest input that [`JniEnv::read_prefix`] reads onto the stack.
pub const STACK_INPUT: usize = 512;

/// The first `len` bytes of a Java `byte[]`, on the stack when they fit in
/// [`STACK_INPUT`] bytes, so that a pattern of a `contains`, `find` or `count` costs no
/// heap allocation.
// the large variant is the point: it keeps a small input off the heap, and an input
// lives only for the call that reads it
#[allow(clippy::large_enum_variant)]
pub enum Input {
    Stack([u8; STACK_INPUT], usize),
    Heap(Vec<u8>),
}

impl std::ops::Deref for Input {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match self {
            Input::Stack(b, n) => &b[..*n],
            Input::Heap(v) => v,
        }
    }
}

/// OpenJDK/HotSpot's `ArraysSupport.SOFT_MAX_ARRAY_LENGTH` (`i32::MAX - 8`). Lengths
/// above this are permanently refused by HotSpot with `Requested array size exceeds VM
/// limit` regardless of heap size, so they are rejected before calling `NewByteArray`.
pub const MAX_JVM_BYTE_ARRAY_LEN: usize = (i32::MAX - 8) as usize;

pub fn checked_jni_len_with(len: usize, max: usize) -> FfiResult<jsize> {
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

/// Bounded replacement payload matching `kind`'s wire format when the original failure
/// payload exceeds JNI's `i32::MAX` `byte[]` limit.
pub fn fallback_throw_payload(kind: jint) -> Vec<u8> {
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

fn unread() -> FfiError {
    FfiError::new(ErrorKind::Malformed, "a byte array could not be read")
}

impl<'l> JniEnv<'l> {
    /// The function table of the JVM's JNI 1.6 interface.
    fn table(self) -> &'l JNINativeInterface__1_6 {
        // SAFETY: by the type's invariant `raw` is a valid `JNIEnv` pointer for `'l`, and the
        // function table it leads to lives as long as the JVM.
        unsafe { &(**self.raw).v1_6 }
    }

    /// Whether an exception is pending, which reaches Java when the native call returns.
    fn exception_pending(self) -> bool {
        // SAFETY: `raw` is the current call's environment, and `ExceptionCheck` may be called
        // with an exception pending.
        unsafe { (self.table().ExceptionCheck)(self.raw) }
    }

    /// The length of a Java array. A null array is refused, since JNI does not define
    /// reading one.
    fn array_len<A: ArrayKind>(self, array: JRef<'_, A>) -> FfiResult<jsize> {
        if array.is_null() {
            return Err(FfiError::new(ErrorKind::Malformed, A::NULL));
        }
        // SAFETY: `raw` is the current call's environment, and `array` is a non-null local
        // reference to an array.
        let len = unsafe { (self.table().GetArrayLength)(self.raw, array.raw) };
        if self.exception_pending() {
            return Err(FfiError::new(ErrorKind::Malformed, A::UNINSPECTED));
        }
        Ok(len.max(0))
    }

    /// The first `len` bytes of a Java `byte[]`, copied to the heap. A copy that left an
    /// exception pending is refused.
    fn read_heap(self, array: JByteArray<'_>, len: jsize) -> FfiResult<Vec<u8>> {
        if array.is_null() || len < 0 {
            return Err(unread());
        }
        let n = len as usize;
        let mut v = Vec::<u8>::with_capacity(n);
        // SAFETY: `raw` is the current call's environment and `array` is a non-null `byte[]`.
        // `v` has room for `n` bytes. `GetByteArrayRegion` checks the range against the array
        // and either fills all `n` bytes or leaves an exception pending, and `set_len` runs
        // only without one.
        unsafe {
            (self.table().GetByteArrayRegion)(
                self.raw,
                array.raw,
                0,
                len,
                v.as_mut_ptr().cast::<jbyte>(),
            );
            if self.exception_pending() {
                return Err(unread());
            }
            v.set_len(n);
        }
        Ok(v)
    }

    /// The bytes of a Java `byte[]`, copied. A null array is refused, and so is a copy that
    /// left an exception pending, which then reaches Java in place of this error. An entry
    /// point reads its arrays before it borrows the object behind a handle.
    pub fn read_bytes(self, array: JByteArray<'_>) -> FfiResult<Vec<u8>> {
        let n = self.array_len(array)?;
        self.read_heap(array, n)
    }

    /// The first `len` bytes of a Java `byte[]` that the Kotlin side fills from the start and
    /// reuses, such as a thread's pattern buffer. A null array, a negative length and a length
    /// past the array's end are refused without reading, and so is a copy that left an
    /// exception pending, which then reaches Java in place of this error.
    pub fn read_prefix(self, array: JByteArray<'_>, len: jint) -> FfiResult<Input> {
        let available = self.array_len(array)?;
        if len < 0 || len > available {
            return Err(FfiError::new(
                ErrorKind::Malformed,
                format!("a length of {len} for a byte array of {available}"),
            ));
        }
        let n = len as usize;
        if n > STACK_INPUT {
            return self.read_heap(array, len).map(Input::Heap);
        }
        let mut b = [0u8; STACK_INPUT];
        // SAFETY: `raw` is the current call's environment, `array` is a `byte[]` that
        // `array_len` found non-null and at least `len` long, and `b` holds at least `len`
        // bytes.
        unsafe {
            (self.table().GetByteArrayRegion)(
                self.raw,
                array.raw,
                0,
                len,
                b.as_mut_ptr().cast::<jbyte>(),
            );
        }
        if self.exception_pending() {
            return Err(unread());
        }
        Ok(Input::Stack(b, n))
    }

    /// A new Java `byte[]` with these bytes, or `Ok(null)` with an `OutOfMemoryError` pending
    /// when the JVM allocation fails. Returns an error when `bytes.len()` exceeds `max_bytes`.
    pub fn new_bytes_with_limit(self, bytes: &[u8], max_bytes: usize) -> FfiResult<JByteArray<'l>> {
        let n = checked_jni_len_with(bytes.len(), max_bytes)?;
        let f = self.table();
        // SAFETY: `raw` is the current call's environment, and `n` is `bytes.len()`, so
        // `SetByteArrayRegion` reads only `bytes`. It is called only on the new array.
        let raw = unsafe {
            let array = (f.NewByteArray)(self.raw, n);
            if !array.is_null() {
                (f.SetByteArrayRegion)(self.raw, array, 0, n, bytes.as_ptr().cast::<jbyte>());
            }
            array
        };
        // the invariant holds: `NewByteArray` returned null or a new local reference
        Ok(JRef {
            raw,
            kind: PhantomData,
        })
    }

    /// A new Java `byte[]` with these bytes, or `Ok(null)` with an `OutOfMemoryError` pending
    /// when the JVM allocation fails. Returns an error when `bytes.len() > MAX_JVM_BYTE_ARRAY_LEN`
    /// so the caller throws a Java exception instead of returning a silent `null` or hitting
    /// HotSpot's VM array-size limit.
    pub fn new_bytes(self, bytes: &[u8]) -> FfiResult<JByteArray<'l>> {
        self.new_bytes_with_limit(bytes, MAX_JVM_BYTE_ARRAY_LEN)
    }

    /// Validate that `out` is a non-null output array of length at least `n` before doing the
    /// work whose results it receives.
    pub fn check_out<A: ArrayKind>(self, out: JRef<'_, A>, n: jsize) -> FfiResult<()> {
        if self.array_len(out)? < n {
            return Err(FfiError::new(
                ErrorKind::Malformed,
                format!("an output array must have length at least {n}"),
            ));
        }
        Ok(())
    }

    /// Store `values` at the start of `out`, refusing null or short arrays and surfacing JNI
    /// exceptions.
    pub fn set_outs(self, out: JLongArray<'_>, values: &[jlong]) -> FfiResult<()> {
        let n = checked_jni_len_with(values.len(), jsize::MAX as usize)?;
        self.check_out(out, n)?;
        // SAFETY: `raw` is the current call's environment, `check_out` found `out` to be a
        // non-null `long[]` of length at least `n`, and `values` holds `n` readable `jlong`s.
        unsafe { (self.table().SetLongArrayRegion)(self.raw, out.raw, 0, n, values.as_ptr()) };
        self.written()
    }

    /// Store `value` in `array[0]`. A null array is refused, and so is a store that left an
    /// exception pending, as one into an empty array or one of another component type does.
    pub fn set_object(self, array: JObjectArray<'_>, value: JByteArray<'_>) -> FfiResult<()> {
        if array.is_null() {
            return Err(FfiError::new(ErrorKind::Malformed, ObjectArray::NULL));
        }
        // SAFETY: `raw` is the current call's environment, `array` is a non-null object array
        // and `value` is null or a valid local reference. JNI checks the index and the
        // component type and throws when one is wrong.
        unsafe { (self.table().SetObjectArrayElement)(self.raw, array.raw, 0, value.raw) };
        self.written()
    }

    fn written(self) -> FfiResult<()> {
        if self.exception_pending() {
            return Err(FfiError::new(
                ErrorKind::Malformed,
                "an output array could not be written",
            ));
        }
        Ok(())
    }

    /// The memory of a direct `ByteBuffer`, or `None` when the buffer is null, empty or not
    /// direct.
    pub fn direct_buffer(self, buffer: JByteBuffer<'l>) -> Option<DirectBuffer<'l>> {
        if buffer.is_null() {
            return None;
        }
        let f = self.table();
        // SAFETY: `raw` is the current call's environment, and `buffer` is a non-null local
        // reference to a `ByteBuffer`.
        let (capacity, address) = unsafe {
            (
                (f.GetDirectBufferCapacity)(self.raw, buffer.raw),
                (f.GetDirectBufferAddress)(self.raw, buffer.raw),
            )
        };
        if capacity <= 0 || address.is_null() {
            return None;
        }
        Some(DirectBuffer {
            address: address.cast::<u8>(),
            capacity: usize::try_from(capacity).unwrap_or(usize::MAX),
            lease: PhantomData,
        })
    }

    /// Throw a `SparklesJniFailure` unless an exception is pending already.
    pub fn throw(self, kind: jint, payload: &[u8]) {
        if self.exception_pending() {
            return;
        }
        let f = self.table();
        // SAFETY: `raw` is the current call's environment, all class, method and signature
        // strings are NUL-terminated static C literals, every JNI reference is checked non-null
        // before use, and `args` matches the `(I[B)V` constructor signature for the duration of
        // `NewObjectA`.
        unsafe {
            let class: jclass = (f.FindClass)(
                self.raw,
                c"io/github/kclejeune/sparkles/jena/internal/ffi/SparklesJniFailure".as_ptr(),
            );
            if class.is_null() {
                return;
            }
            let ctor = (f.GetMethodID)(self.raw, class, c"<init>".as_ptr(), c"(I[B)V".as_ptr());
            if ctor.is_null() {
                return;
            }
            let Ok(bytes) = self
                .new_bytes(payload)
                .or_else(|_| self.new_bytes(&fallback_throw_payload(kind)))
            else {
                return;
            };
            if bytes.is_null() {
                return;
            }
            let args = [jvalue { i: kind }, jvalue { l: bytes.raw }];
            let failure = (f.NewObjectA)(self.raw, class, ctor, args.as_ptr());
            if !failure.is_null() {
                (f.Throw)(self.raw, failure);
            }
        }
    }
}

#[cfg(test)]
pub mod mock_jni {
    use super::*;
    use jni_sys::{
        JNINativeInterface_, jarray, jboolean, jbyteArray, jlongArray, jmethodID, jobjectArray,
        jthrowable,
    };
    use std::cell::{Cell, RefCell};
    use std::ffi::{c_char, c_void};
    use uniffi::Lift;

    type Env = *mut JNIEnv;

    #[derive(Default)]
    pub struct MockState {
        pub pending_exception: bool,
        pub thrown_kind: Option<jint>,
        pub thrown_payload: Vec<u8>,
        pub fail_new_byte_array: bool,
        pub fail_set_long: bool,
        pub last_long_out: Option<jlong>,
        pub long_out: Vec<jlong>,
        pub arrays: Vec<Vec<u8>>,
        pub long_array_len: jsize,
        pub object_out: Option<jbyteArray>,
    }

    thread_local! {
        static STATE: RefCell<MockState> = RefCell::new(MockState::default());
        /// The memory of every direct buffer made on this thread. It is leaked and the list
        /// only grows, so a lease stays valid, and a reference keeps naming its own buffer,
        /// whatever buffers or harnesses are made later. The cells let a test read memory
        /// that a lease still writes.
        static DIRECT: RefCell<Vec<&'static [Cell<u8>]>> = const { RefCell::new(Vec::new()) };
    }

    /// The memory behind a reference that `Harness::direct_buffer` made.
    fn direct_memory(buffer: jobject) -> &'static [Cell<u8>] {
        let idx = (buffer as usize).checked_sub(DIRECT_BUFFER_TAG).unwrap();
        DIRECT.with(|d| d.borrow()[idx])
    }

    // SAFETY: zero-arg placeholder installed into unused mock JNI slots only; it is NOT
    // ABI-compatible with arbitrary JNI signatures, so untouched slots must stay unreachable
    // and every slot exercised by tests must be overwritten with a correctly typed mock.
    unsafe extern "system" fn unimplemented_jni() {
        panic!("unexpected JNI table call in test");
    }

    // SAFETY: test mock matching JNI `ExceptionCheck` ABI; reads only thread-local `STATE`.
    unsafe extern "system" fn exception_check(_env: Env) -> jboolean {
        STATE.with(|s| s.borrow().pending_exception)
    }

    // SAFETY: test mock matching JNI `FindClass` ABI; returns a non-null sentinel class tag.
    unsafe extern "system" fn find_class(_env: Env, _name: *const c_char) -> jclass {
        1usize as jclass
    }

    // SAFETY: test mock matching JNI `GetMethodID` ABI; returns a non-null sentinel method tag.
    unsafe extern "system" fn get_method_id(
        _env: Env,
        _class: jclass,
        _name: *const c_char,
        _sig: *const c_char,
    ) -> jmethodID {
        2usize as jmethodID
    }

    // SAFETY: test mock matching JNI `NewByteArray` ABI; allocates a mock buffer in `STATE`.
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

    // SAFETY: test mock matching JNI `SetByteArrayRegion` ABI; caller passes a valid
    // readable buffer `buf` of at least `len` bytes and a valid mock array tag `array`.
    unsafe extern "system" fn set_byte_array_region(
        _env: Env,
        array: jbyteArray,
        start: jsize,
        len: jsize,
        buf: *const jbyte,
    ) {
        let idx = (array as usize).checked_sub(1).unwrap();
        // SAFETY: JNI `SetByteArrayRegion` caller guarantees `buf` is valid for `len` bytes.
        let src = unsafe { std::slice::from_raw_parts(buf as *const u8, len as usize) };
        STATE.with(|s| {
            let mut st = s.borrow_mut();
            let dst = &mut st.arrays[idx];
            dst[start as usize..start as usize + len as usize].copy_from_slice(src);
        });
    }

    // SAFETY: test mock matching JNI `GetArrayLength` ABI; inspects thread-local `STATE`.
    unsafe extern "system" fn get_array_length(_env: Env, array: jarray) -> jsize {
        if array as usize == LONG_ARRAY_TAG {
            return STATE.with(|s| s.borrow().long_array_len);
        }
        if array as usize == OBJECT_ARRAY_TAG {
            return 1;
        }
        let idx = (array as usize).checked_sub(1).unwrap();
        STATE.with(|s| s.borrow().arrays[idx].len() as jsize)
    }

    // SAFETY: test mock matching JNI `GetByteArrayRegion` ABI; caller passes a writable
    // destination buffer `buf` of at least `len` bytes and a valid mock array tag `array`.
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
            // SAFETY: caller provides a writable, non-overlapping buffer `buf` of `len` bytes.
            unsafe {
                std::ptr::copy_nonoverlapping(src.as_ptr(), buf as *mut u8, src.len());
            }
        });
    }

    // SAFETY: test mock matching JNI `SetLongArrayRegion` ABI; caller passes a valid
    // readable pointer `buf` to at least one `jlong`.
    unsafe extern "system" fn set_long_array_region(
        _env: Env,
        _array: jlongArray,
        start: jsize,
        len: jsize,
        buf: *const jlong,
    ) {
        STATE.with(|s| {
            let mut st = s.borrow_mut();
            if st.fail_set_long {
                st.pending_exception = true;
            } else {
                // SAFETY: JNI `SetLongArrayRegion` caller guarantees `buf` points to
                // `len >= 1` initialized `jlong`s.
                let values = unsafe { std::slice::from_raw_parts(buf, len as usize) };
                st.last_long_out = Some(values[0]);
                let end = start as usize + values.len();
                if st.long_out.len() < end {
                    st.long_out.resize(end, 0);
                }
                st.long_out[start as usize..end].copy_from_slice(values);
            }
        });
    }

    // SAFETY: test mock matching JNI `SetObjectArrayElement` ABI; records the value.
    unsafe extern "system" fn set_object_array_element(
        _env: Env,
        array: jobjectArray,
        index: jsize,
        value: jobject,
    ) {
        assert_eq!(array as usize, OBJECT_ARRAY_TAG);
        assert_eq!(index, 0);
        STATE.with(|s| s.borrow_mut().object_out = Some(value as jbyteArray));
    }

    // SAFETY: test mock matching JNI `NewObjectA` ABI for `(I[B)V`; caller passes `args`
    // pointing to two initialized `jvalue`s (`i: jint`, `l: jbyteArray`).
    unsafe extern "system" fn new_object_a(
        _env: Env,
        _class: jclass,
        _method: jmethodID,
        args: *const jvalue,
    ) -> jobject {
        // SAFETY: `throw` passes a 2-element `[jvalue; 2]` whose first element holds `.i`.
        let kind = unsafe { (*args).i };
        // SAFETY: `throw` passes a 2-element `[jvalue; 2]` whose second element holds `.l` (`jbyteArray`).
        let arr = unsafe { (*args.add(1)).l as jbyteArray };
        let idx = (arr as usize).checked_sub(1).unwrap();
        STATE.with(|s| {
            let mut st = s.borrow_mut();
            st.thrown_kind = Some(kind);
            st.thrown_payload = st.arrays[idx].clone();
        });
        3usize as jobject
    }

    // SAFETY: test mock matching JNI `Throw` ABI; records pending exception in `STATE`.
    unsafe extern "system" fn throw_obj(_env: Env, _obj: jthrowable) -> jint {
        STATE.with(|s| s.borrow_mut().pending_exception = true);
        0
    }

    // Test mock of JNI `GetDirectBufferCapacity`.
    extern "system" fn get_direct_buffer_capacity(_env: Env, buffer: jobject) -> jlong {
        direct_memory(buffer).len() as jlong
    }

    // Test mock of JNI `GetDirectBufferAddress`. The memory is never freed, and its cells
    // allow writes through the address.
    extern "system" fn get_direct_buffer_address(_env: Env, buffer: jobject) -> *mut c_void {
        direct_memory(buffer).as_ptr().cast_mut().cast::<c_void>()
    }

    pub const LONG_ARRAY_TAG: usize = 0x10000;
    pub const OBJECT_ARRAY_TAG: usize = 0x20000;
    pub const DIRECT_BUFFER_TAG: usize = 0x30000;

    /// A value that `handle_address` refuses, which a handle may hold: zero, or one with the
    /// lowest bit set, as UniFFI marks a handle of the foreign side.
    fn refused(raw: jlong) -> jlong {
        assert!(raw == 0 || raw & 1 == 1);
        raw
    }

    /// A zero or foreign handle, lent to a call.
    pub fn bad_handle<T: 'static>(raw: jlong) -> JHandle<'static, T> {
        JHandle {
            raw: refused(raw),
            object: PhantomData,
        }
    }

    /// A zero or foreign handle, given back to be freed.
    pub fn bad_owned_handle<T>(raw: jlong) -> OwnedHandle<T> {
        OwnedHandle {
            raw: refused(raw),
            object: PhantomData,
        }
    }

    /// A reference that only the mock table reads, which accepts the tag as an object of the
    /// kind `K`.
    fn tagged<'h, K>(raw: jobject) -> JRef<'h, K> {
        JRef {
            raw,
            kind: PhantomData,
        }
    }

    pub struct Harness {
        _table: Box<JNINativeInterface_>,
        jni_env: JNIEnv,
    }

    impl Harness {
        pub fn new() -> Self {
            STATE.with(|s| *s.borrow_mut() = MockState::default());
            let words = std::mem::size_of::<JNINativeInterface_>() / std::mem::size_of::<usize>();
            let mut raw = vec![unimplemented_jni as *const () as usize; words];
            // SAFETY: `JNINativeInterface_` is a C struct of pointer-sized function/data
            // slots and `raw` has exact size `size_of::<JNINativeInterface_>()`, so copying
            // initializes every slot to a non-null pointer before `assume_init`. Because
            // `unimplemented_jni` is not ABI-compatible with arbitrary JNI signatures,
            // every slot called by tests must be replaced below with a correctly typed mock
            // and all untouched slots must remain unreachable.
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
            table.v1_6.SetObjectArrayElement = set_object_array_element;
            table.v1_6.GetDirectBufferCapacity = get_direct_buffer_capacity;
            table.v1_6.GetDirectBufferAddress = get_direct_buffer_address;
            let jni_env: JNIEnv = &*table;
            Self {
                _table: table,
                jni_env,
            }
        }

        /// The environment of a native call on this thread, whose table the harness owns.
        /// JNI declares the pointer mutable, and no mock writes through it.
        pub fn env(&self) -> JniEnv<'_> {
            JniEnv {
                raw: std::ptr::from_ref(&self.jni_env).cast_mut(),
                call: PhantomData,
            }
        }

        /// A new direct buffer of `len` zeroed bytes. Buffers made before it stay valid.
        pub fn direct_buffer(&self, len: usize) -> JByteBuffer<'_> {
            let memory: &'static [Cell<u8>] = Box::leak(vec![Cell::new(0); len].into_boxed_slice());
            tagged(DIRECT.with(|d| {
                let mut d = d.borrow_mut();
                d.push(memory);
                (DIRECT_BUFFER_TAG + d.len() - 1) as jobject
            }))
        }

        pub fn direct_bytes(&self, buffer: JByteBuffer<'_>) -> Vec<u8> {
            direct_memory(buffer.raw).iter().map(Cell::get).collect()
        }

        pub fn push_bytes(&self, bytes: &[u8]) -> JByteArray<'_> {
            tagged(STATE.with(|s| {
                let mut st = s.borrow_mut();
                st.arrays.push(bytes.to_vec());
                st.arrays.len() as jbyteArray
            }))
        }

        pub fn set_long_array(&self, len: jsize, fail_write: bool) -> JLongArray<'_> {
            STATE.with(|s| {
                let mut st = s.borrow_mut();
                st.long_array_len = len;
                st.fail_set_long = fail_write;
            });
            tagged(LONG_ARRAY_TAG as jlongArray)
        }

        pub fn set_fail_new_byte_array(&self, fail: bool) {
            STATE.with(|s| s.borrow_mut().fail_new_byte_array = fail);
        }

        pub fn bytes_of(&self, array: JByteArray<'_>) -> Vec<u8> {
            let idx = (array.raw as usize).checked_sub(1).unwrap();
            STATE.with(|s| s.borrow().arrays[idx].clone())
        }

        pub fn last_long_out(&self) -> Option<jlong> {
            STATE.with(|s| s.borrow().last_long_out)
        }

        pub fn long_out(&self) -> Vec<jlong> {
            STATE.with(|s| s.borrow().long_out.clone())
        }

        pub fn object_array(&self) -> JObjectArray<'_> {
            tagged(OBJECT_ARRAY_TAG as jobjectArray)
        }

        pub fn take_object_out(&self) -> Option<JByteArray<'_>> {
            STATE.with(|s| s.borrow_mut().object_out.take()).map(tagged)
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

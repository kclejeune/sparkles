package io.github.kclejeune.sparkles.jena.internal.ffi

import java.nio.ByteBuffer

/**
 * Hand-written JNI calls for the reads that small requests make most often (P04 §5.4):
 * beginning a read transaction, `contains` and its batched form, `count`, `find` and its
 * cursor's later batches, and preparing and executing a query and reading its later
 * batches, each on the head snapshot or in a read transaction, applying a write
 * transaction's batches, and freeing the read transactions, queries and cursors these make.
 *
 * A UniFFI call through JNA costs a few microseconds of dispatch, status records and
 * buffer structures, and a method call also clones the object's handle in a call of its
 * own. For these reads that was most of their time. The entry points live in the same
 * native library (`crates/sparkles-ffi/src/jni_calls.rs`), call the same Rust methods as
 * the UniFFI exports and pass the same bytes, so only the transport differs. They work on
 * the objects UniFFI made: a call borrows the object's handle under the object's UniFFI
 * call counter and `Reference.reachabilityFence` (`uniffiBorrowHandle`, which the
 * `ffiBindings` task adds to the generated classes), so neither a concurrent `close` nor
 * the JVM GC / `Cleaner` can free the object until after the call completes, and objects
 * they return are wrapped in the generated classes.
 *
 * Errors arrive as the same `FfiException` and `InternalException` that UniFFI throws.
 * Each function falls back to its UniFFI call when its group is off. All are off when the
 * system property `sparkles.jni` is `false`, or when the library could not be loaded for
 * JNI (as when another class loader in the JVM has loaded it already). The property can
 * also list the groups to turn on, of `read`, `contains`, `count`, `find`, `query` and
 * `write`, which the benchmark uses to measure each call on its own.
 *
 * A pattern and a write batch pass as the writer's own array and its length, so the
 * Kotlin side makes no copy of them, and a pattern of up to 512 bytes is read onto the
 * native stack. The small results of a call (`done`, cursor handles, timings) come back in
 * a per-thread `long[]`, and a batch of rows is the one array a call returns.
 */
public object SparklesJni {
    /** The entry points' version, which `jni_calls.rs` must return. */
    private const val ABI_VERSION = 9

    private val groups: Set<String> = System.getProperty("sparkles.jni")?.trim()?.lowercase().let { p ->
        when (p) {
            null, "", "true" -> setOf("read", "contains", "count", "find", "query", "write")
            "false" -> emptySet()
            else -> p.split(',').map { it.trim() }.toSet()
        }
    }

    /** Whether any call goes through JNI. Each flag is read once, so the JIT can fold the checks. */
    @JvmField
    public val ENABLED: Boolean = groups.isNotEmpty() && load()

    private val extensions = ENABLED && try {
        readExtensions() == 2
    } catch (_: UnsatisfiedLinkError) {
        false
    }

    /** Beginning a read transaction, and freeing one. */
    @JvmField
    public val READ: Boolean = ENABLED && "read" in groups

    /** `contains`. */
    @JvmField
    public val CONTAINS: Boolean = ENABLED && "contains" in groups

    /** `find` with its first batch, a cursor's later batches, and freeing the cursor. */
    @JvmField
    public val FIND: Boolean = ENABLED && "find" in groups

    /** `count`. */
    @JvmField
    public val COUNT: Boolean = ENABLED && "count" in groups

    /**
     * Preparing and executing a query, reading the later batches of the query and of its
     * SELECT cursor with their native time, and freeing the query.
     */
    @JvmField
    public val QUERY: Boolean = ENABLED && "query" in groups

    /** Applying a write transaction's batch. */
    @JvmField
    public val WRITE: Boolean = ENABLED && "write" in groups

    /**
     * Each thread's output slots for the calls that return scalars beside an array. A call
     * reads them before it returns, and none of these calls runs inside another on the
     * same thread.
     */
    private val OUT: ThreadLocal<LongArray> = ThreadLocal.withInitial { LongArray(8) }

    /** Each thread's holder of a SELECT's variables, as `executeTimed` returns them. */
    private val VARS: ThreadLocal<Array<Any?>> = ThreadLocal.withInitial { arrayOfNulls(1) }

    /** The first `len` bytes of `bytes`, for the UniFFI calls, which take a whole array. */
    private fun exact(bytes: ByteArray, len: Int): ByteArray {
        if (len < 0 || len > bytes.size) {
            throw IllegalArgumentException("prefix length $len out of bounds for array of size ${bytes.size}")
        }
        return if (len == bytes.size) bytes else bytes.copyOf(len)
    }

    private fun load(): Boolean {
        // the library UniFFI loaded, which NativeLoader names before the first call
        val path = System.getProperty("uniffi.component.sparkles_ffi.libraryOverride")?.takeIf { it.isNotBlank() }
            ?: return false
        val actual = try {
            System.load(path)
            abiVersion()
        } catch (_: UnsatisfiedLinkError) {
            return false
        } catch (_: SecurityException) {
            return false
        }
        checkAbi(actual)
        return true
    }

    // QueryOpts also crosses the UniFFI fallback, so a mismatched library
    // cannot safely handle queries over either transport.
    public fun checkAbi(actual: Int) {
        if (actual != ABI_VERSION) {
            throw UnsatisfiedLinkError("Sparkles JNI ABI $actual is incompatible with ABI $ABI_VERSION")
        }
    }

    private inline fun <R> jni(block: () -> R): R = try {
        block()
    } catch (f: SparklesJniFailure) {
        throw f.toException()
    }

    public fun beginRead(ds: FfiDataset): FfiReadTxn {
        if (!READ) return ds.beginRead()
        // counted native call
        val h = ds.uniffiBorrowHandle { jni { beginRead(it) } }
        return FfiReadTxn(UniffiWithHandle, h)
    }

    /** Whether graph-only reads would bypass dataset inference, through JNI when the `find` group is on. */
    public fun hasQueryInference(ds: FfiDataset): Boolean {
        if (!FIND) return ds.hasQueryInference()
        // counted native call
        return ds.uniffiBorrowHandle { jni { hasQueryInferenceNative(it) } }
    }

    public fun contains(ds: FfiDataset, pattern: ByteArray): Boolean = contains(ds, pattern, pattern.size)

    public fun contains(t: FfiReadTxn, pattern: ByteArray): Boolean = contains(t, pattern, pattern.size)

    /** Whether a quad matches the pattern in the first `len` bytes of `pattern`. */
    public fun contains(ds: FfiDataset, pattern: ByteArray, len: Int): Boolean {
        if (!CONTAINS) return ds.contains(exact(pattern, len))
        // counted native call
        return ds.uniffiBorrowHandle { jni { containsHead(it, pattern, len) } }
    }

    public fun contains(t: FfiReadTxn, pattern: ByteArray, len: Int): Boolean {
        if (!CONTAINS) return t.contains(exact(pattern, len))
        // counted native call
        return t.uniffiBorrowHandle { jni { containsRead(it, pattern, len) } }
    }

    /** Whether [containsTerms] and [resolveTerms] can be called. */
    public val containsTerms: Boolean get() = CONTAINS && extensions

    /**
     * Whether a quad of four engine ids is there: 1 or 0, or -1 when the ids are not the
     * dataset's now. `uid` and the ids come from [resolveTerms]. An id of -1 is a term that
     * was unknown when commits had added `added` terms.
     */
    public fun containsTerms(ds: FfiDataset, uid: Long, added: Long, s: Long, p: Long, o: Long, g: Long): Int {
        // counted native call
        return ds.uniffiBorrowHandle { jni { containsTermsNative(it, 0, uid, added, s, p, o, g) } }
    }

    public fun containsTerms(t: FfiReadTxn, uid: Long, added: Long, s: Long, p: Long, o: Long, g: Long): Int {
        // counted native call
        return t.uniffiBorrowHandle { jni { containsTermsNative(0, it, uid, added, s, p, o, g) } }
    }

    /**
     * [contains], which also sets `out` to the generation's number, the count of terms that
     * commits added to it, and the ids of the subject, predicate, object and graph.
     * `out[0]` is 0 when the pattern has a term whose id cannot be kept.
     */
    public fun resolveTerms(ds: FfiDataset, pattern: ByteArray, len: Int, out: LongArray): Boolean {
        // counted native call
        return ds.uniffiBorrowHandle { jni { resolveTermsNative(it, 0, pattern, len, out) } }
    }

    public fun resolveTerms(t: FfiReadTxn, pattern: ByteArray, len: Int, out: LongArray): Boolean {
        // counted native call
        return t.uniffiBorrowHandle { jni { resolveTermsNative(0, it, pattern, len, out) } }
    }

    /** The number of quads that match the pattern in the first `len` bytes of `pattern`. */
    public fun count(ds: FfiDataset, pattern: ByteArray, len: Int): Long {
        if (!COUNT) return ds.count(exact(pattern, len)).toLong()
        // counted native call
        return ds.uniffiBorrowHandle { jni { countHead(it, pattern, len) } }
    }

    public fun count(t: FfiReadTxn, pattern: ByteArray, len: Int): Long {
        if (!COUNT) return t.count(exact(pattern, len)).toLong()
        // counted native call
        return t.uniffiBorrowHandle { jni { countRead(it, pattern, len) } }
    }

    /** The answers of a batch of probes, one byte per pattern, through JNI when the `contains` group is on. */
    public fun containsAll(ds: FfiDataset, patterns: ByteArray): ByteArray {
        if (!CONTAINS) return ds.containsAll(patterns)
        // counted native call
        return ds.uniffiBorrowHandle { jni { containsAllHead(it, patterns) } }
    }

    public fun containsAll(t: FfiReadTxn, patterns: ByteArray): ByteArray {
        if (!CONTAINS) return t.containsAll(patterns)
        // counted native call
        return t.uniffiBorrowHandle { jni { containsAllRead(it, patterns) } }
    }

    public fun find(ds: FfiDataset, pattern: ByteArray, firstRows: Int): FindResult = find(ds, pattern, pattern.size, firstRows)

    public fun find(t: FfiReadTxn, pattern: ByteArray, firstRows: Int): FindResult = find(t, pattern, pattern.size, firstRows)

    /** `find` of the pattern in the first `len` bytes of `pattern`. */
    public fun find(ds: FfiDataset, pattern: ByteArray, len: Int, firstRows: Int): FindResult {
        if (!FIND) return ds.find(exact(pattern, len), firstRows.toUInt())
        val out = OUT.get()
        // counted native call
        val batch = ds.uniffiBorrowHandle { jni { findHead(it, pattern, len, firstRows, out) } }
        return findResult(batch, out[0])
    }

    public fun find(t: FfiReadTxn, pattern: ByteArray, len: Int, firstRows: Int): FindResult {
        if (!FIND) return t.find(exact(pattern, len), firstRows.toUInt())
        val out = OUT.get()
        // counted native call
        val batch = t.uniffiBorrowHandle { jni { findRead(it, pattern, len, firstRows, out) } }
        return findResult(batch, out[0])
    }

    public fun executeOneShot(ds: FfiDataset, patterns: ByteArray): ByteArray? {
        if (!QUERY || !FIND || !extensions) return null
        // counted native call
        return ds.uniffiBorrowHandle { jni { executeOneShotNative(it, 0, patterns) } }
    }

    public fun executeOneShot(txn: FfiReadTxn, patterns: ByteArray): ByteArray? {
        if (!QUERY || !FIND || !extensions) return null
        // counted native call
        return txn.uniffiBorrowHandle { jni { executeOneShotNative(0, it, patterns) } }
    }

    public fun findNamed(ds: FfiDataset, pattern: ByteArray, len: Int, rows: Int): FindResult {
        if (!FIND || !extensions) return find(ds, pattern, len, rows)
        val out = OUT.get()
        // counted native call
        val bytes = ds.uniffiBorrowHandle { jni { findNamedNative(it, 0, pattern, len, rows, out) } }
        return findResult(bytes, out[0])
    }

    public fun findNamed(txn: FfiReadTxn, pattern: ByteArray, len: Int, rows: Int): FindResult {
        if (!FIND || !extensions) return find(txn, pattern, len, rows)
        val out = OUT.get()
        // counted native call
        val bytes = txn.uniffiBorrowHandle { jni { findNamedNative(0, it, pattern, len, rows, out) } }
        return findResult(bytes, out[0])
    }

    public val directFind: Boolean get() = FIND && extensions

    public val directQuery: Boolean get() = QUERY && extensions

    /** One iterator owns the writable buffer. Decode under the same lease,
     * copying every node and cell before the next native call. */
    public class Frames {
        private val buffer = ByteBuffer.allocateDirect(256 * 1024)
        private val view = buffer.asReadOnlyBuffer()
        private val empty = ByteArray(0)

        @Synchronized
        public fun find(cursor: FfiCursor, rows: Int, decode: (ByteBuffer) -> Unit): Boolean? {
            if (!directFind) return null
            // counted native call
            val frame = cursor.uniffiBorrowHandle { jni { cursorDirect(it, rows, buffer) } }
            if (frame == 0L) return null
            decode(view.clear().limit((frame ushr 1).toInt()))
            return frame and 1L != 0L
        }

        @Synchronized
        public fun query(q: FfiQuery, cursor: FfiSelectCursor?, rows: Int, decode: (ByteBuffer) -> Unit): TimedBatch {
            check(directQuery)
            val out = OUT.get()
            // counted native call
            val bytes = if (cursor != null) {
                cursor.uniffiBorrowHandle { jni { queryDirect(0, it, rows, buffer, out) } }
            } else {
                q.uniffiBorrowHandle { jni { queryDirect(it, 0, rows, buffer, out) } }
            }
            val done = out[0] != 0L
            val nanos = out[1]
            if (bytes == null) decode(view.clear().limit(out[2].toInt()))
            return TimedBatch(bytes ?: empty, done, nanos)
        }
    }

    private fun findResult(batch: ByteArray, cursor: Long): FindResult =
        FindResult(batch, if (cursor == 0L) null else FfiCursor(UniffiWithHandle, cursor))

    public fun nextBatch(c: FfiCursor, maxRows: Int): Batch {
        if (!FIND) return c.nextBatch(maxRows.toUInt())
        val out = OUT.get()
        // counted native call
        val batch = c.uniffiBorrowHandle { jni { cursorNext(it, maxRows, out) } }
        return Batch(batch, out[0] != 0L)
    }

    /**
     * The next batch of a query's result, with the native nanoseconds the query has
     * gathered since they were last taken, in one native call.
     */
    public fun nextBatchTimed(q: FfiQuery, maxRows: Int): TimedBatch {
        if (!QUERY) {
            val b = q.nextBatch(maxRows.toUInt())
            return TimedBatch(b.batch, b.done, q.takeNativeNanos().toLong())
        }
        val out = OUT.get()
        // counted native call
        val batch = q.uniffiBorrowHandle { jni { queryNextBatchTimed(it, maxRows, out) } }
        return TimedBatch(batch, out[0] != 0L, out[1])
    }

    /** The next batch of a SELECT cursor with its native nanoseconds, in one native call. */
    public fun nextBatchTimed(c: FfiSelectCursor, maxRows: Int): TimedBatch {
        if (!QUERY) {
            val b = c.nextBatch(maxRows.toUInt())
            return TimedBatch(b.batch, b.done, c.takeNativeNanos().toLong())
        }
        val out = OUT.get()
        // counted native call
        val batch = c.uniffiBorrowHandle { jni { selectCursorNextBatchTimed(it, maxRows, out) } }
        return TimedBatch(batch, out[0] != 0L, out[1])
    }

    /** Apply the write batch in the first `len` bytes of `batch`. */
    public fun apply(w: FfiWriteTxn, batch: ByteArray, len: Int): ApplyStats {
        if (!WRITE) return w.apply(exact(batch, len))
        val out = OUT.get()
        // counted native call
        w.uniffiBorrowHandle { jni { writeApply(it, batch, len, out) } }
        return ApplyStats(out[0].toULong(), out[1].toULong())
    }

    /**
     * Whether a query's options cross in JNI's byte array. Options with functions hold a
     * reference of their own to a native object, which only the side that reads the array
     * would release. A call that fails before that would leak it, so these options take the
     * UniFFI call, which borrows the receiver first and hands the reference over with the call.
     */
    private fun direct(opts: QueryOpts): Boolean = QUERY && opts.extensions == null

    public fun prepareQuery(ds: FfiDataset, text: String, opts: QueryOpts): FfiQuery {
        if (!direct(opts)) return ds.prepareQuery(text, opts)
        val t = text.encodeToByteArray()
        val o = encode(opts)
        // counted native call
        val h = ds.uniffiBorrowHandle { jni { prepareHead(it, t, o) } }
        return FfiQuery(UniffiWithHandle, h)
    }

    public fun prepareQuery(txn: FfiReadTxn, text: String, opts: QueryOpts): FfiQuery {
        if (!direct(opts)) return txn.prepareQuery(text, opts)
        val t = text.encodeToByteArray()
        val o = encode(opts)
        // counted native call
        val h = txn.uniffiBorrowHandle { jni { prepareRead(it, t, o) } }
        return FfiQuery(UniffiWithHandle, h)
    }

    /**
     * Run a prepared query. With `auto`, Sparkles streams every query outside a write
     * transaction that has no initial bindings, and the query's later batches can then fail
     * as the rows are read.
     */
    public fun execute(q: FfiQuery, firstRows: Int, auto: Boolean = false): Execution {
        if (!QUERY) return q.executeWith(firstRows.toUInt(), auto)
        // counted native call
        val bytes = q.uniffiBorrowHandle { jni { execute(it, firstRows, auto) } }
        return FfiConverterTypeExecution.read(ByteBuffer.wrap(bytes))
    }

    /**
     * Run a prepared query as [execute] does, returning its [Execution] paired with the
     * pure native execution and encoding nanoseconds measured inside Rust.
     */
    public fun executeTimed(q: FfiQuery, firstRows: Int, auto: Boolean = false): TimedExecution {
        if (!QUERY) return q.executeWithTimed(firstRows.toUInt(), auto)
        val out = OUT.get()
        val vars = VARS.get()
        // counted native call
        val batch = q.uniffiBorrowHandle { jni { executeTimed(it, firstRows, auto, out, vars) } }
        val kind = FfiQueryKind.entries[out[0].toInt()]
        val variables = if (kind == FfiQueryKind.SELECT) {
            val names = vars[0] as ByteArray
            vars[0] = null
            decodeVariables(names)
        } else {
            emptyList()
        }
        val timing = Timing(
            Double.fromBits(out[4]),
            Double.fromBits(out[5]),
            Double.fromBits(out[6]),
            Double.fromBits(out[7]),
        )
        val execution = Execution(kind, variables, out[1] != 0L, batch, out[2] != 0L, timing)
        return TimedExecution(execution, out[3].toULong())
    }

    /** The variables `executeTimed` writes: each one's UTF-8 length as a little-endian `u32`, then its bytes. */
    private fun decodeVariables(b: ByteArray): List<String> {
        val names = ArrayList<String>()
        var pos = 0
        while (pos < b.size) {
            val n = (b[pos].toInt() and 0xff) or
                ((b[pos + 1].toInt() and 0xff) shl 8) or
                ((b[pos + 2].toInt() and 0xff) shl 16) or
                ((b[pos + 3].toInt() and 0xff) shl 24)
            pos += 4
            names.add(String(b, pos, n, Charsets.UTF_8))
            pos += n
        }
        return names
    }

    /** The options in UniFFI's serialization of the record, which the Rust side reads back. */
    private fun encode(opts: QueryOpts): ByteArray {
        check(opts.extensions == null) { "options with functions own a native reference" }
        val buf = ByteBuffer.allocate(FfiConverterTypeQueryOpts.allocationSize(opts).toInt())
        FfiConverterTypeQueryOpts.write(opts, buf)
        return buf.array().copyOf(buf.position())
    }

    // The generated classes' clean actions call these (the `ffiBindings` task), and make
    // UniFFI's call when they return false.

    @JvmStatic
    internal fun freeReadTxn(handle: Long): Boolean {
        if (!READ) return false
        // counted native call
        jni { freeReadTxnNative(handle) }
        return true
    }

    @JvmStatic
    internal fun freeQuery(handle: Long): Boolean {
        if (!QUERY) return false
        // counted native call
        jni { freeQueryNative(handle) }
        return true
    }

    @JvmStatic
    internal fun freeCursor(handle: Long): Boolean {
        if (!FIND) return false
        // counted native call
        jni { freeCursorNative(handle) }
        return true
    }

    /**
     * The failure paths, for the tests: `kind` 1 throws UniFFI's exception for an error, 2
     * panics in Rust and throws its `InternalException`, and others return `kind`.
     */
    public fun selfTest(kind: Int): Int {
        check(ENABLED) { "the JNI calls are off" }
        return jni { selfTestNative(kind) }
    }

    @JvmStatic private external fun selfTestNative(kind: Int): Int
    @JvmStatic private external fun resolveTermsNative(ds: Long, txn: Long, pattern: ByteArray, len: Int, out: LongArray): Boolean
    @JvmStatic private external fun containsTermsNative(ds: Long, txn: Long, uid: Long, added: Long, s: Long, p: Long, o: Long, g: Long): Int
    @JvmStatic private external fun executeOneShotNative(ds: Long, txn: Long, patterns: ByteArray): ByteArray?
    @JvmStatic private external fun readExtensions(): Int
    @JvmStatic private external fun queryDirect(query: Long, cursor: Long, rows: Int, buffer: ByteBuffer, out: LongArray): ByteArray?
    @JvmStatic private external fun cursorDirect(cursor: Long, rows: Int, buffer: ByteBuffer): Long
    @JvmStatic private external fun findNamedNative(ds: Long, txn: Long, pattern: ByteArray, len: Int, rows: Int, out: LongArray): ByteArray
    @JvmStatic private external fun abiVersion(): Int
    @JvmStatic private external fun beginRead(dataset: Long): Long
    @JvmStatic private external fun hasQueryInferenceNative(dataset: Long): Boolean
    @JvmStatic private external fun containsHead(dataset: Long, pattern: ByteArray, len: Int): Boolean
    @JvmStatic private external fun containsRead(txn: Long, pattern: ByteArray, len: Int): Boolean
    @JvmStatic private external fun countHead(dataset: Long, pattern: ByteArray, len: Int): Long
    @JvmStatic private external fun countRead(txn: Long, pattern: ByteArray, len: Int): Long
    @JvmStatic private external fun containsAllHead(dataset: Long, patterns: ByteArray): ByteArray
    @JvmStatic private external fun containsAllRead(txn: Long, patterns: ByteArray): ByteArray
    @JvmStatic private external fun findHead(dataset: Long, pattern: ByteArray, len: Int, firstRows: Int, out: LongArray): ByteArray
    @JvmStatic private external fun findRead(txn: Long, pattern: ByteArray, len: Int, firstRows: Int, out: LongArray): ByteArray
    @JvmStatic private external fun cursorNext(cursor: Long, maxRows: Int, out: LongArray): ByteArray
    @JvmStatic private external fun prepareHead(dataset: Long, text: ByteArray, options: ByteArray): Long
    @JvmStatic private external fun prepareRead(txn: Long, text: ByteArray, options: ByteArray): Long
    @JvmStatic private external fun execute(query: Long, firstRows: Int, auto: Boolean): ByteArray
    @JvmStatic private external fun executeTimed(query: Long, firstRows: Int, auto: Boolean, out: LongArray, vars: Array<Any?>): ByteArray
    @JvmStatic private external fun queryNextBatchTimed(query: Long, maxRows: Int, out: LongArray): ByteArray
    @JvmStatic private external fun selectCursorNextBatchTimed(cursor: Long, maxRows: Int, out: LongArray): ByteArray
    @JvmStatic private external fun writeApply(txn: Long, batch: ByteArray, len: Int, out: LongArray)

    @JvmStatic private external fun freeReadTxnNative(txn: Long)
    @JvmStatic private external fun freeQueryNative(query: Long)
    @JvmStatic private external fun freeCursorNative(cursor: Long)
}

/** A batch of a query or a SELECT cursor, with the native nanoseconds taken with it. */
public class TimedBatch(public val batch: ByteArray, public val done: Boolean, public val nativeNanos: Long)

/**
 * What the JNI entry points throw: an `FfiError` in UniFFI's serialization (`kind` 0), or
 * a panic's message in UTF-8 (`kind` 1). It is replaced at once by the exception UniFFI
 * throws for the same failure, so it carries no stack trace.
 */
internal class SparklesJniFailure(private val kind: Int, private val payload: ByteArray) :
    RuntimeException(null, null, false, false) {
    fun toException(): Exception = when (kind) {
        0 -> FfiConverterTypeFfiError.read(ByteBuffer.wrap(payload))
        else -> InternalException(payload.decodeToString())
    }
}

// The native reservation must outlive UniFFI's RustBuffer, including when a
// converter fails. These calls return only JVM-owned data after the copy.
public fun FfiQuery.executeWith(firstRows: UInt, auto: Boolean): Execution =
    FfiDelivery().use { it.execute(this, firstRows, auto) }

public fun FfiQuery.execute(firstRows: UInt): Execution = executeWith(firstRows, false)

public fun FfiQuery.executeWithTimed(firstRows: UInt, auto: Boolean): TimedExecution =
    FfiDelivery().use { it.executeTimed(this, firstRows, auto) }

public fun FfiQuery.nextBatch(maxRows: UInt): Batch =
    FfiDelivery().use { it.queryBatch(this, maxRows) }

public fun FfiSelectCursor.nextBatch(maxRows: UInt): Batch =
    FfiDelivery().use { it.cursorBatch(this, maxRows) }

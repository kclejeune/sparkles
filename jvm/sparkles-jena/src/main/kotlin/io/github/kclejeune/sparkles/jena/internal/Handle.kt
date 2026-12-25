package io.github.kclejeune.sparkles.jena.internal

import io.github.kclejeune.sparkles.jena.CommitInfo
import io.github.kclejeune.sparkles.jena.CommitReceipt
import io.github.kclejeune.sparkles.jena.SparklesFunctions
import io.github.kclejeune.sparkles.jena.SparklesInvalidException
import io.github.kclejeune.sparkles.jena.SparklesOptions
import io.github.kclejeune.sparkles.jena.SparklesBulkSink
import io.github.kclejeune.sparkles.jena.SparklesVolatility
import org.apache.jena.sparql.JenaTransactionException
import io.github.kclejeune.sparkles.jena.internal.ffi.Capabilities
import io.github.kclejeune.sparkles.jena.internal.ffi.FfiDataset
import io.github.kclejeune.sparkles.jena.internal.ffi.FfiExtensions
import io.github.kclejeune.sparkles.jena.internal.ffi.FfiReadTxn
import io.github.kclejeune.sparkles.jena.internal.ffi.FfiWriteTxn
import io.github.kclejeune.sparkles.jena.internal.ffi.Receipt
import io.github.kclejeune.sparkles.jena.internal.ffi.SparklesJni
import org.apache.jena.query.ReadWrite
import org.apache.jena.query.TxnType
import org.apache.jena.sparql.function.FunctionFactory
import java.time.Instant
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong

/** Operations sent to the worker in one batch at most, and bytes. */
internal const val WRITE_BATCH_OPS = 4096
internal const val WRITE_BATCH_BYTES = 1 shl 20

/**
 * One open native dataset, shared by every `DatasetGraphSparkles` that opened the same
 * directory in this JVM. The transaction of each thread lives here, so that all of them
 * see it.
 */
internal class Handle(val key: String?, val ffi: FfiDataset, val options: SparklesOptions) {
    val ownerDatasetId: String by lazy { ffi { ffi.ownerDatasetId() } }
    val refs = AtomicInteger(1)

    @Volatile
    var closed = false

    val txns: ThreadLocal<TxnState?> = ThreadLocal()
    val lastReceipt: ThreadLocal<CommitReceipt?> = ThreadLocal()

    /** Write transactions that have not ended, aborted when the dataset closes. */
    val openWrites: MutableSet<TxnState> = ConcurrentHashMap.newKeySet()
    private val sinks = ConcurrentHashMap<Thread, SparklesBulkSink>()

    // Shared by all aliases. A synchronous load listener cannot take the writer
    // that its caller is about to acquire on this same thread.
    private val loading = ThreadLocal<Boolean>()

    fun <T> duringLoad(action: () -> T): T {
        checkNoSink()
        loading.set(true)
        try {
            return action()
        } finally {
            loading.remove()
        }
    }

    fun checkNoSink() {
        if (loading.get() == true) {
            throw JenaTransactionException("this thread is loading data on the dataset")
        }
        if (sinks.containsKey(Thread.currentThread())) {
            throw JenaTransactionException("this thread has an active bulk sink on the dataset")
        }
    }

    @Synchronized
    fun registerSink(sink: SparklesBulkSink): Thread {
        checkOpen()
        if (txns.get() != null) throw JenaTransactionException("bulk loads run outside a transaction")
        checkNoSink()
        return Thread.currentThread().also { sinks[it] = sink }
    }

    fun closeSinksFor(dsg: io.github.kclejeune.sparkles.jena.DatasetGraphSparkles) {
        for (sink in ArrayList(sinks.values)) if (sink.dsg === dsg) sink.close()
    }

    fun releaseSink(owner: Thread, sink: SparklesBulkSink) {
        sinks.remove(owner, sink)
    }

    val capabilities: Capabilities by lazy { ffi { ffi.capabilities() } }

    /** The functions, aggregates and property functions Sparkles evaluates. */
    val knownFunctions: Set<String> by lazy { capabilities.functions.toHashSet() }
    val knownAggregates: Set<String> by lazy { capabilities.aggregates.toHashSet() }
    val knownPropertyFunctions: Set<String> by lazy { capabilities.propertyFunctions.toHashSet() }

    /** The registrations of recent queries that call pure functions of Jena's registry. */
    private val jenaCalls = ConcurrentHashMap<JenaCalls, FfiExtensions>()

    /**
     * The functions of `base` and those of `jena`, by IRI. A query makes no registration of
     * its own when an earlier one called the same functions.
     */
    fun extensions(base: SparklesFunctions?, jena: Map<String, FunctionFactory>): FfiExtensions {
        val calls = JenaCalls(base, jena.toMap())
        jenaCalls[calls]?.let { return it }
        val entries = ArrayList<SparklesFunctions.Entry>()
        base?.entries?.let(entries::addAll)
        for ((iri, factory) in jena) {
            entries.add(
                SparklesFunctions.Entry.Scalar(
                    iri, 0, SparklesFunctions.MAX_ARITY, SparklesVolatility.IMMUTABLE, jenaFunction(iri, factory),
                ),
            )
        }
        val made = SparklesFunctions.install(entries)
        // A query that runs keeps its own reference, and the collector frees the rest.
        if (jenaCalls.size >= MAX_JENA_CALLS) jenaCalls.clear()
        jenaCalls[calls] = made
        return made
    }

    /** The dataset's prefixes, read once and kept up to date by this JVM's changes. */
    val prefixes: ConcurrentHashMap<String, String> by lazy { ConcurrentHashMap(ffi { ffi.prefixes() }) }

    val nativeQueries = AtomicLong()
    val preparedQueries = AtomicLong()
    val fallbackQueries = AtomicLong()
    val smallQueries = AtomicLong()
    val nativeUpdates = AtomicLong()
    val fallbackUpdates = AtomicLong()
    val queryFailures = AtomicLong()
    val queryTimeNanos = AtomicLong()

    fun checkOpen() {
        if (closed) throw SparklesInvalidException("Closed", "the dataset is closed")
    }

    /** Abort what is still open and free the native dataset. */
    @Synchronized
    fun shutdown() {
        closed = true
        // copied with toArray, which a concurrent removal cannot break as toList can
        for (sink in ArrayList(sinks.values)) sink.close()
        sinks.clear()
        for (t in ArrayList(openWrites)) {
            t.abortedByClose = true
            try {
                t.write?.abort()
            } catch (_: RuntimeException) {
            } finally {
                t.release()
            }
        }
        openWrites.clear()
        txns.get()?.let { if (it.mode == ReadWrite.WRITE && !it.active) txns.remove() }
        ffi.close()
    }
}

private const val MAX_JENA_CALLS = 64

/** The key of a registration. Functions and factories compare by identity unless they define equality. */
private data class JenaCalls(val base: SparklesFunctions?, val jena: Map<String, FunctionFactory>)

/** The transaction of one thread. */
internal class TxnState(val handle: Handle, val type: TxnType) {
    /** How many query functions the thread was in when the transaction began. */
    val depth: Int = CallbackScope.depth()

    @Volatile
    var mode: ReadWrite = if (type == TxnType.WRITE) ReadWrite.WRITE else ReadWrite.READ

    @Volatile
    var read: FfiReadTxn? = null

    // Volatile because Handle.shutdown on another thread clears it when the dataset closes.
    @Volatile
    var write: FfiWriteTxn? = null

    /** True once another thread closed the dataset and aborted this write transaction. */
    @Volatile
    var abortedByClose = false

    /** Throw if closing the dataset aborted this transaction, so that its writes are not lost silently. */
    fun checkNotAbortedByClose() {
        if (abortedByClose || (mode == ReadWrite.WRITE && write == null)) {
            throw JenaTransactionException("the write transaction was aborted because the dataset was closed")
        }
    }

    /** Capture the writer before checking close; a concurrent abort then fails in native code. */
    fun writeOrThrow(): FfiWriteTxn {
        val w = write
        if (abortedByClose || w == null) {
            throw JenaTransactionException("the write transaction was aborted because the dataset was closed")
        }
        return w
    }

    /** The commit the transaction started from (for promotion). */
    var baseSeq: Long = 0

    /** False once the transaction has ended; its iterators then throw. */
    @Volatile
    var active = true

    /** The producer may call back into the dataset. Never let it commit a partial parse. */
    var loading = false

    private var writer: TermWriter? = null
    var ops = 0

    fun addOp(op: Int, g: org.apache.jena.graph.Node?, s: org.apache.jena.graph.Node, p: org.apache.jena.graph.Node, o: org.apache.jena.graph.Node) {
        val writer = this.writer ?: TermWriter().also { this.writer = it }
        writer.buf.put(op)
        writer.graph(g)
        writer.term(s)
        writer.term(p)
        writer.term(o)
        ops++
        if (ops >= WRITE_BATCH_OPS || writer.buf.size >= WRITE_BATCH_BYTES) flush()
    }

    /** Send the buffered writes to the worker. */
    fun flush() {
        if (ops == 0) return
        val writer = checkNotNull(this.writer)
        try {
            val w = writeOrThrow()
            // the batch passes as the writer's own array, which is reused once the call returns
            ffi { SparklesJni.apply(w, writer.buf.array, writer.buf.size) }
        } finally {
            writer.reset()
            ops = 0
        }
    }

    /** Free the native objects. */
    fun release() {
        active = false
        read?.close()
        read = null
        write?.close()
        write = null
        handle.openWrites.remove(this)
    }
}

internal fun Receipt.toReceipt(): CommitReceipt = CommitReceipt(committed, commit.toInfo(), datasetId)

internal fun io.github.kclejeune.sparkles.jena.internal.ffi.CommitInfo.toInfo(): CommitInfo = CommitInfo(
    seq.toLong(),
    Instant.ofEpochMilli(timestampMs),
    kind,
    inserted.toLong(),
    deleted.toLong(),
    quads.toLong(),
)

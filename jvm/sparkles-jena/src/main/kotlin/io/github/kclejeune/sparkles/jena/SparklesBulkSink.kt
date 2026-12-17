package io.github.kclejeune.sparkles.jena

import io.github.kclejeune.sparkles.jena.internal.Tag
import io.github.kclejeune.sparkles.jena.internal.TermWriter
import io.github.kclejeune.sparkles.jena.internal.ffi
import io.github.kclejeune.sparkles.jena.internal.ffi.SparklesJni
import io.github.kclejeune.sparkles.jena.internal.ffi.FfiWriteTxn
import io.github.kclejeune.sparkles.jena.internal.toReceipt
import org.apache.jena.graph.Node
import org.apache.jena.graph.Triple
import org.apache.jena.riot.system.StreamRDFBase
import org.apache.jena.sparql.core.Quad

/**
 * A `StreamRDF` that loads what it is sent into one write transaction, sending quads in
 * batches of 65,536, and commits at [finish]. Closing it before [finish] aborts the load.
 * It holds the dataset's writer lock from [start] to [finish], so the thread that feeds
 * it must not begin a write transaction on the dataset meanwhile.
 */
public class SparklesBulkSink internal constructor(internal val dsg: DatasetGraphSparkles) : StreamRDFBase(), AutoCloseable {
    private var write: FfiWriteTxn? = null
    private var owner: Thread? = null
    private var operation: SparklesOperation? = null
    // Shutdown must be able to interrupt admission even if another sink still owns the writer.
    @Volatile private var closeRequested = false
    @Volatile private var acquiring: SparklesOperation? = null
    private val writer = TermWriter()
    private var ops = 0
    private var finished = false
    private var receipt: CommitReceipt? = null

    /** Quads sent so far. */
    @Volatile public var count: Long = 0
        private set

    private fun txn(): FfiWriteTxn {
        dsg.checkOpen()
        check(!finished) { "the bulk load has finished" }
        write?.let { return it }
        dsg.checkNoTxn("bulkSink.start")
        val control = SparklesOperation()
        operation = control
        acquiring = control
        try {
            check(!closeRequested) { "the bulk load has closed" }
            owner = dsg.handle.registerSink(this)
            val w = ffi { dsg.handle.ffi.beginWriteWith(null, false, control.native) }
                ?: throw IllegalStateException("the write transaction did not start")
            if (finished || dsg.isClosed() || dsg.handle.closed) {
                w.abort()
                w.close()
                throw IllegalStateException("the dataset closed while starting the bulk load")
            }
            write = w
            return w
        } catch (e: Throwable) {
            releaseOwner()
            throw e
        } finally {
            acquiring = null
        }
    }

    @Synchronized
    override fun start() {
        txn()
    }

    override fun triple(triple: Triple): Unit = add(Quad.defaultGraphIRI, triple.subject, triple.predicate, triple.`object`)

    override fun quad(quad: Quad) {
        val g = quad.graph
        add(if (g == null || g === Quad.tripleInQuad) Quad.defaultGraphIRI else g, quad.subject, quad.predicate, quad.`object`)
    }

    @Synchronized
    private fun add(g: Node, s: Node, p: Node, o: Node) {
        val w = txn()
        writer.buf.put(Tag.OP_ADD)
        writer.graph(g)
        writer.term(s)
        writer.term(p)
        writer.term(o)
        ops++
        count++
        if (ops >= BATCH || writer.buf.size >= io.github.kclejeune.sparkles.jena.internal.WRITE_BATCH_BYTES) flushPending(w)
    }

    private fun flushPending(w: FfiWriteTxn) {
        if (ops == 0) return
        try {
            // the batch passes as the writer's own array, which is reused once the call returns
            ffi { SparklesJni.apply(w, writer.buf.array, writer.buf.size) }
        } finally {
            writer.reset()
            ops = 0
        }
    }

    override fun base(base: String?) {}

    override fun prefix(prefix: String, iri: String) {
        dsg.prefixes().add(prefix, iri)
    }

    /** Send the rest and commit. */
    @Synchronized
    override fun finish() {
        val w = txn()
        try {
            flushPending(w)
            val r = ffi { w.commit() }.toReceipt()
            receipt = r
            dsg.setLastReceipt(r)
        } finally {
            finished = true
            w.close()
            write = null
            releaseOwner()
        }
    }

    /** The receipt of the commit, once [finish] has run. */
    @Synchronized
    public fun receipt(): CommitReceipt? = receipt

    /** Abort the load if it has not finished. */
    override fun close() {
        closeRequested = true
        try {
            acquiring?.cancel()
        } catch (_: IllegalStateException) {
            // Admission finished and released its control before cancellation.
        }
        abortPending()
    }

    @Synchronized
    private fun abortPending() {
        if (finished) return
        finished = true
        writer.reset()
        ops = 0
        val w = write
        write = null
        operation?.cancel()
        releaseOwner()
        if (w == null) return
        try {
            w.abort()
        } finally {
            w.close()
        }
    }

    private fun releaseOwner() {
        owner?.let { dsg.handle.releaseSink(it, this) }
        owner = null
        operation?.close()
        operation = null
    }

    private companion object {
        const val BATCH = 65_536
    }
}

package io.github.kclejeune.sparkles.jena.internal

import io.github.kclejeune.sparkles.jena.internal.ffi.FfiCursor
import io.github.kclejeune.sparkles.jena.internal.ffi.FfiDataset
import io.github.kclejeune.sparkles.jena.internal.ffi.FfiQuery
import io.github.kclejeune.sparkles.jena.internal.ffi.FfiReadTxn
import io.github.kclejeune.sparkles.jena.internal.ffi.FfiWriteTxn
import io.github.kclejeune.sparkles.jena.internal.ffi.FindResult
import io.github.kclejeune.sparkles.jena.internal.ffi.FfiOperation
import io.github.kclejeune.sparkles.jena.internal.ffi.GroupsOpts
import io.github.kclejeune.sparkles.jena.internal.ffi.AlgorithmOpts
import io.github.kclejeune.sparkles.jena.internal.ffi.QueryOpts
import io.github.kclejeune.sparkles.jena.internal.ffi.SparklesJni
import org.apache.jena.graph.Node
import org.apache.jena.graph.Triple
import org.apache.jena.sparql.JenaTransactionException
import org.apache.jena.sparql.core.Quad
import org.apache.jena.util.iterator.ClosableIterator

/** The first `find` batch, and the largest later one (P04 §5.2). */
internal const val FIRST_FIND_ROWS = 64
internal const val MAX_FIND_ROWS = 4096

/** What reads run on: the head snapshot, a read transaction, or a write transaction's view. */
internal sealed interface Source {
    /** `find` of the pattern in the first `len` bytes of `pattern`. */
    fun find(pattern: ByteArray, len: Int, firstRows: Int): FindResult
    fun findNamed(pattern: ByteArray, len: Int, firstRows: Int): FindResult = find(pattern, len, firstRows)
    fun count(pattern: ByteArray, len: Int): Long
    fun contains(pattern: ByteArray, len: Int): Boolean
    fun executeOneShot(patterns: ByteArray): ByteArray? = null

    /** Whether [containsTerms] and [resolveTerms] work here, for [NodeIds]. */
    val namesTerms: Boolean get() = false
    fun containsTerms(uid: Long, added: Long, s: Long, p: Long, o: Long, g: Long): Int = -1
    fun resolveTerms(pattern: ByteArray, len: Int, out: LongArray): Boolean = contains(pattern, len)

    fun find(pattern: ByteArray, firstRows: Int): FindResult = find(pattern, pattern.size, firstRows)
    fun count(pattern: ByteArray): Long = count(pattern, pattern.size)
    fun contains(pattern: ByteArray): Boolean = contains(pattern, pattern.size)

    /** Whether each pattern of a batch matches a quad: one byte per pattern, one native call. */
    fun containsAll(patterns: ByteArray): ByteArray
    fun graphNames(): ByteArray
    fun prepareQuery(text: String, opts: QueryOpts): FfiQuery

    /** Every quad of a pattern in one batch, one native call however many there are. */
    fun findAll(pattern: ByteArray): ByteArray

    /** The graph overview of what this source reads. A source other than the head ignores the request's `at`. */
    fun groups(request: ByteArray, opts: GroupsOpts, operation: FfiOperation): ByteArray

    fun algorithmStats(request: ByteArray, opts: AlgorithmOpts, operation: FfiOperation): ByteArray

    // The head and read transactions make their small, frequent calls through JNI (SparklesJni).
    class Head(private val ds: FfiDataset) : Source {
        override fun find(pattern: ByteArray, len: Int, firstRows: Int) = ffi { SparklesJni.find(ds, pattern, len, firstRows) }
        override fun findNamed(pattern: ByteArray, len: Int, firstRows: Int) = ffi { SparklesJni.findNamed(ds, pattern, len, firstRows) }
        override fun executeOneShot(patterns: ByteArray) = ffi { SparklesJni.executeOneShot(ds, patterns) }
        override fun count(pattern: ByteArray, len: Int) = ffi { SparklesJni.count(ds, pattern, len) }
        override fun contains(pattern: ByteArray, len: Int) = ffi { SparklesJni.contains(ds, pattern, len) }
        override val namesTerms get() = SparklesJni.containsTerms
        override fun containsTerms(uid: Long, added: Long, s: Long, p: Long, o: Long, g: Long) =
            ffi { SparklesJni.containsTerms(ds, uid, added, s, p, o, g) }
        override fun resolveTerms(pattern: ByteArray, len: Int, out: LongArray) =
            ffi { SparklesJni.resolveTerms(ds, pattern, len, out) }
        override fun containsAll(patterns: ByteArray) = ffi { SparklesJni.containsAll(ds, patterns) }
        override fun graphNames() = ffi { ds.graphNames() }
        override fun findAll(pattern: ByteArray) = ffi { ds.findAll(pattern) }
        override fun prepareQuery(text: String, opts: QueryOpts) = ffi { SparklesJni.prepareQuery(ds, text, opts) }
        override fun groups(request: ByteArray, opts: GroupsOpts, operation: FfiOperation) = ffi { ds.graphGroups(request, opts, operation) }
        override fun algorithmStats(request: ByteArray, opts: AlgorithmOpts, operation: FfiOperation) = ffi { ds.algorithmStats(request, opts, operation) }
    }

    class Read(private val t: FfiReadTxn) : Source {
        override fun find(pattern: ByteArray, len: Int, firstRows: Int) = ffi { SparklesJni.find(t, pattern, len, firstRows) }
        override fun findNamed(pattern: ByteArray, len: Int, firstRows: Int) = ffi { SparklesJni.findNamed(t, pattern, len, firstRows) }
        override fun executeOneShot(patterns: ByteArray) = ffi { SparklesJni.executeOneShot(t, patterns) }
        override fun count(pattern: ByteArray, len: Int) = ffi { SparklesJni.count(t, pattern, len) }
        override fun contains(pattern: ByteArray, len: Int) = ffi { SparklesJni.contains(t, pattern, len) }
        override val namesTerms get() = SparklesJni.containsTerms
        override fun containsTerms(uid: Long, added: Long, s: Long, p: Long, o: Long, g: Long) =
            ffi { SparklesJni.containsTerms(t, uid, added, s, p, o, g) }
        override fun resolveTerms(pattern: ByteArray, len: Int, out: LongArray) =
            ffi { SparklesJni.resolveTerms(t, pattern, len, out) }
        override fun containsAll(patterns: ByteArray) = ffi { SparklesJni.containsAll(t, patterns) }
        override fun graphNames() = ffi { t.graphNames() }
        override fun findAll(pattern: ByteArray) = ffi { t.findAll(pattern) }
        override fun prepareQuery(text: String, opts: QueryOpts) = ffi { SparklesJni.prepareQuery(t, text, opts) }
        override fun groups(request: ByteArray, opts: GroupsOpts, operation: FfiOperation) = ffi { t.graphGroups(request, opts, operation) }
        override fun algorithmStats(request: ByteArray, opts: AlgorithmOpts, operation: FfiOperation) = ffi { t.algorithmStats(request, opts, operation) }
    }

    class Write(private val t: FfiWriteTxn) : Source {
        override fun find(pattern: ByteArray, len: Int, firstRows: Int) = ffi { t.find(pattern.copyOf(len), firstRows.toUInt()) }
        override fun count(pattern: ByteArray, len: Int) = ffi { t.count(pattern.copyOf(len)).toLong() }
        override fun contains(pattern: ByteArray, len: Int) = ffi { t.contains(pattern.copyOf(len)) }
        override fun containsAll(patterns: ByteArray) = ffi { t.containsAll(patterns) }
        override fun graphNames() = ffi { t.graphNames() }
        override fun findAll(pattern: ByteArray) = ffi { t.findAll(pattern) }
        override fun prepareQuery(text: String, opts: QueryOpts) = ffi { t.prepareQuery(text, opts) }
        override fun groups(request: ByteArray, opts: GroupsOpts, operation: FfiOperation) = ffi { t.graphGroups(request, opts, operation) }
        override fun algorithmStats(request: ByteArray, opts: AlgorithmOpts, operation: FfiOperation) = ffi { t.algorithmStats(request, opts, operation) }
    }
}

/**
 * The quads of a `find`: the first batch came with the call, and later batches are
 * fetched when the current one is used up, doubling from 64 quads to 4096. Inside a
 * transaction it throws `JenaTransactionException` once the transaction has ended.
 */
internal class QuadIter(
    first: FindResult,
    private val txn: TxnState?,
    /** the quads of the union graph carry `Quad.unionGraph` as their graph, as in Jena */
    private val unionGraph: Boolean,
    /** drop the default graph's quads (`findNG` with a wildcard) */
    private val namedOnly: Boolean,
) : MutableIterator<Quad>, org.apache.jena.atlas.lib.Closeable, AutoCloseable {
    private var cursor: FfiCursor? = first.cursor
    private val decoder = RowDecoder()
    private var batch: RowBatch = decoder.decode(first.batch)
    private var row = 0
    private var nextSize = FIRST_FIND_ROWS * 2
    private var pending: Quad? = null

    private var closed = false

    private var frames: SparklesJni.Frames? = null

    @Synchronized
    private fun fetch(): Boolean {
        val c = cursor ?: return false
        val direct = if (SparklesJni.directFind) {
            frames ?: SparklesJni.Frames().also { frames = it }
        } else null
        val done = ffi { direct?.find(c, nextSize) { batch = decoder.decode(it) } } ?: run {
            val b = ffi { SparklesJni.nextBatch(c, nextSize) }
            batch = decoder.decode(b.batch)
            b.done
        }
        nextSize = minOf(nextSize * 2, MAX_FIND_ROWS)
        row = 0
        if (done) closeCursor(drained = true)
        return batch.rows > 0
    }

    private fun decodeRow(): Quad {
        val i = row * 4
        val cells = batch.cells
        row++
        val g = if (unionGraph) Quad.unionGraph else decoder.node(cells[i])
        return Quad.create(g, decoder.node(cells[i + 1]), decoder.node(cells[i + 2]), decoder.node(cells[i + 3]))
    }

    override fun hasNext(): Boolean {
        if (closed) return false
        try {
            if (txn != null && !txn.active) throw JenaTransactionException("the transaction of this iterator has ended")
            if (Thread.currentThread().isInterrupted) throw org.apache.jena.query.QueryCancelledException()
            return advance()
        } catch (t: Throwable) {
            close()
            throw t
        }
    }

    private fun advance(): Boolean {
        while (pending == null) {
            if (row >= batch.rows && !fetch()) {
                close()
                return false
            }
            val q = decodeRow()
            if (namedOnly && q.isDefaultGraph) continue
            pending = q
        }
        return true
    }

    override fun next(): Quad {
        if (!hasNext()) throw NoSuchElementException()
        val q = pending!!
        pending = null
        return q
    }

    override fun remove() = throw UnsupportedOperationException("remove")

    /** Free the cursor. One that reported `done` has freed its state natively already. */
    private fun closeCursor(drained: Boolean = false) {
        cursor?.let {
            if (!drained) it.release()
            it.close()
        }
        cursor = null
        frames = null
    }

    override fun close() {
        if (closed) return
        closed = true
        pending = null
        batch = EMPTY_BATCH
        decoder.clear()
        closeCursor()
    }

    private companion object {
        val EMPTY_BATCH = RowBatch(0, 4, IntArray(0))
    }
}

/** The triples of a [QuadIter], for a graph view. */
internal class TripleIter(private val quads: QuadIter) : ClosableIterator<Triple> {
    override fun hasNext(): Boolean = quads.hasNext()
    override fun next(): Triple = quads.next().asTriple()
    override fun remove() = throw UnsupportedOperationException("remove")
    override fun close() = quads.close()
}

/** The triples of a batch of quads (four columns, the graph first). */
internal fun decodeTriples(bytes: ByteArray): List<Triple> {
    val d = RowDecoder()
    val b = d.decode(bytes)
    return (0 until b.rows).map { r ->
        val i = r * 4
        Triple.create(d.node(b.cells[i + 1]), d.node(b.cells[i + 2]), d.node(b.cells[i + 3]))
    }
}

/** The nodes of a batch of one column. */
internal fun decodeColumn(bytes: ByteArray): List<Node> {
    val d = RowDecoder()
    val b = d.decode(bytes)
    return (0 until b.rows).mapNotNull { d.node(b.cells[it]) }
}

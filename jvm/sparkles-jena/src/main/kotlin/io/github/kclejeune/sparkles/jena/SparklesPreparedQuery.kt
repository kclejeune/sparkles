package io.github.kclejeune.sparkles.jena

import io.github.kclejeune.sparkles.jena.internal.ffi.execute
import io.github.kclejeune.sparkles.jena.internal.CancelWatcher
import io.github.kclejeune.sparkles.jena.internal.RowDecoder
import io.github.kclejeune.sparkles.jena.internal.encodeTerms
import io.github.kclejeune.sparkles.jena.internal.ffi
import io.github.kclejeune.sparkles.jena.internal.ffi.FfiPlan
import io.github.kclejeune.sparkles.jena.internal.ffi.FfiQuery
import io.github.kclejeune.sparkles.jena.internal.ffi.FfiQueryKind
import io.github.kclejeune.sparkles.jena.internal.ffi.SparklesJni
import org.apache.jena.graph.Node
import org.apache.jena.query.QueryCancelledException
import org.apache.jena.sparql.engine.binding.BindingBuilder
import org.apache.jena.query.ReadWrite
import org.apache.jena.sparql.core.Quad
import org.apache.jena.sparql.core.Var
import org.apache.jena.sparql.engine.binding.Binding
import java.util.Collections

/** The SPARQL query form of a [SparklesPreparedQuery]. */
public enum class PreparedQueryKind {
    SELECT,
    ASK,
    CONSTRUCT,
    DESCRIBE,
}

/**
 * A SPARQL query parsed and validated once for repeated parameterized execution (P04 item 32).
 *
 * Eager `SELECT`, `ASK`, and unbound `CONSTRUCT`/`DESCRIBE` executions reuse the retained
 * parsed AST (planning per execution against the target snapshot); scalar-bound `CONSTRUCT`
 * and `DESCRIBE` executions re-parse from the prepared text.
 *
 * Each execution runs against the calling thread's active transaction on the owning
 * [DatasetGraphSparkles] (read, write, or pinned historical view), or against the
 * dataset's current head snapshot when outside a transaction.
 */
public class SparklesPreparedQuery internal constructor(
    private val owner: DatasetGraphSparkles,
    private val plan: FfiPlan,
) : AutoCloseable {
    public val kind: PreparedQueryKind = when (ffi { plan.kind() }) {
        FfiQueryKind.SELECT -> PreparedQueryKind.SELECT
        FfiQueryKind.ASK -> PreparedQueryKind.ASK
        FfiQueryKind.CONSTRUCT -> PreparedQueryKind.CONSTRUCT
        FfiQueryKind.DESCRIBE -> PreparedQueryKind.DESCRIBE
    }

    public val text: String = ffi { plan.text() }

    // Preserve Jena's parsed SELECT * order even when a comment or literal mentions
    // a variable first. Native extensions may have no Jena parse, so keep their metadata.
    public val variables: List<String> = Collections.unmodifiableList(ffi { plan.variables() }.let { native ->
        if (native.size < 2) return@let native
        try {
            val parsed = org.apache.jena.query.QueryFactory.create(text, org.apache.jena.query.Syntax.syntaxARQ)
            parsed.resultVars.takeIf { parsed.isQueryResultStar && it.toSet() == native.toSet() } ?: native
        } catch (_: org.apache.jena.query.QueryException) {
            native
        }
    })

    public val parameters: List<String> = Collections.unmodifiableList(ffi { plan.parameters() })

    @Volatile
    private var closed: Boolean = false

    public fun isClosed(): Boolean = closed

    private fun checkUsable() {
        if (closed) throw SparklesInvalidException("Closed", "the prepared query is closed")
        owner.checkOpen()
    }

    private fun bindNative(
        names: List<String>,
        values: List<Node?>,
        timeoutMillis: Long?,
        maxRows: Long?,
    ): FfiQuery {
        checkUsable()
        require(timeoutMillis == null || timeoutMillis >= 0) { "timeoutMillis must be nonnegative" }
        require(maxRows == null || maxRows >= 0) { "maxRows must be nonnegative" }
        if (Thread.currentThread().isInterrupted) throw QueryCancelledException()
        val seen = HashSet<String>()
        for ((i, raw) in names.withIndex()) {
            val name = if (raw.startsWith('?') || raw.startsWith('$')) raw.substring(1) else raw
            if (name !in parameters || !seen.add(name) || values[i]?.isConcrete != true) {
                throw SparklesInvalidException("Invalid", "unknown, repeated or non-concrete binding for '$raw'")
            }
        }
        val encoded = if (names.isEmpty()) ByteArray(0) else encodeTerms(values)
        val timeout = timeoutMillis?.toULong()
        val limit = maxRows?.toULong()

        owner.pinnedRead()?.let { pinned ->
            return ffi { plan.bindRead(pinned, names, encoded, timeout, limit) }
        }
        val txn = owner.txn()
        if (txn != null) {
            if (txn.mode == ReadWrite.WRITE || txn.write != null) {
                txn.flush()
                return ffi { plan.bindWrite(txn.writeOrThrow(), names, encoded, timeout, limit) }
            }
            val read = txn.read ?: throw org.apache.jena.sparql.JenaTransactionException("the transaction has ended")
            return ffi { plan.bindRead(read, names, encoded, timeout, limit) }
        }
        return ffi { plan.bind(names, encoded, timeout, limit) }
    }

    private fun unpackMap(bindings: Map<String, Node>): Pair<List<String>, List<Node?>> {
        if (bindings.isEmpty()) return emptyList<String>() to emptyList()
        val names = ArrayList<String>(bindings.size)
        val values = ArrayList<Node?>(bindings.size)
        for ((k, v) in bindings) {
            names.add(k)
            values.add(v)
        }
        return names to values
    }

    private fun unpackBinding(bindings: Binding): Pair<List<String>, List<Node?>> {
        if (bindings.isEmpty) return emptyList<String>() to emptyList()
        val names = ArrayList<String>()
        val values = ArrayList<Node?>()
        val it = bindings.vars()
        while (it.hasNext()) {
            val v = it.next()
            names.add(v.varName)
            values.add(bindings.get(v))
        }
        return names to values
    }

    /** Execute a prepared `SELECT` query with parameter bindings and return its solutions. */
    @JvmOverloads
    public fun executeSelect(
        bindings: Map<String, Node> = emptyMap(),
        timeoutMillis: Long? = null,
        maxRows: Long? = null,
    ): List<Binding> {
        val (names, values) = unpackMap(bindings)
        return runSelect(names, values, timeoutMillis, maxRows)
    }

    /** Execute a prepared `SELECT` query with Jena [Binding] parameters and return its solutions. */
    @JvmOverloads
    public fun executeSelect(
        bindings: Binding,
        timeoutMillis: Long? = null,
        maxRows: Long? = null,
    ): List<Binding> {
        val (names, values) = unpackBinding(bindings)
        return runSelect(names, values, timeoutMillis, maxRows)
    }

    /** Bind the snapshot now and read solutions on demand. Close after early termination. */
    @JvmOverloads
    public fun streamSelect(
        bindings: Map<String, Node> = emptyMap(),
        timeoutMillis: Long? = null,
        maxRows: Long? = null,
    ): PreparedRows<Binding> {
        val (names, values) = unpackMap(bindings)
        return selectRows(names, values, timeoutMillis, maxRows, true)
    }

    private fun runSelect(
        names: List<String>, values: List<Node?>, timeoutMillis: Long?, maxRows: Long?,
    ): List<Binding> = selectRows(names, values, timeoutMillis, maxRows, false).use { it.asSequence().toList() }

    private fun selectRows(
        names: List<String>, values: List<Node?>, timeoutMillis: Long?, maxRows: Long?, auto: Boolean,
    ): PreparedRows<Binding> {
        if (kind != PreparedQueryKind.SELECT) {
            throw SparklesInvalidException("Invalid", "expected a SELECT prepared query, got $kind")
        }
        val vars = variables.map { Var.alloc(it) }
        val query = bindNative(names, values, timeoutMillis, maxRows)
        return PreparedRows(owner, query, auto, variables) { decoder, cells, base, columns ->
            val builder = BindingBuilder.create()
            for (i in vars.indices) {
                val column = columns[i]
                if (column >= 0) decoder.node(cells[base + column])?.let { builder.add(vars[i], it) }
            }
            builder.build()
        }
    }

    /** Execute a prepared `ASK` query with parameter bindings and return its boolean answer. */
    @JvmOverloads
    public fun executeAsk(
        bindings: Map<String, Node> = emptyMap(),
        timeoutMillis: Long? = null,
    ): Boolean {
        val (names, values) = unpackMap(bindings)
        return runAsk(names, values, timeoutMillis)
    }

    /** Execute a prepared `ASK` query with Jena [Binding] parameters and return its boolean answer. */
    @JvmOverloads
    public fun executeAsk(
        bindings: Binding,
        timeoutMillis: Long? = null,
    ): Boolean {
        val (names, values) = unpackBinding(bindings)
        return runAsk(names, values, timeoutMillis)
    }

    private fun runAsk(
        names: List<String>,
        values: List<Node?>,
        timeoutMillis: Long?,
    ): Boolean {
        if (kind != PreparedQueryKind.ASK) {
            throw SparklesInvalidException("Invalid", "expected an ASK prepared query, got $kind")
        }
        val query = bindNative(names, values, timeoutMillis, null)
        owner.handle.preparedQueries.incrementAndGet()
        try {
            CancelWatcher.watch(query)
            return ffi { query.execute(1u) }.boolean
        } catch (t: Throwable) {
            owner.handle.queryFailures.incrementAndGet()
            throw t
        } finally {
            CancelWatcher.unwatch(query)
            owner.handle.queryTimeNanos.addAndGet(query.takeNativeNanos().toLong())
            query.release()
            query.close()
        }
    }

    /** Execute a prepared `CONSTRUCT` or `DESCRIBE` query and return its resulting quads. */
    @JvmOverloads
    public fun executeConstruct(
        bindings: Map<String, Node> = emptyMap(),
        timeoutMillis: Long? = null,
        maxRows: Long? = null,
    ): List<Quad> {
        val (names, values) = unpackMap(bindings)
        return runConstruct(names, values, timeoutMillis, maxRows)
    }

    /** Execute a prepared `CONSTRUCT` or `DESCRIBE` query with Jena [Binding] parameters. */
    @JvmOverloads
    public fun executeConstruct(
        bindings: Binding,
        timeoutMillis: Long? = null,
        maxRows: Long? = null,
    ): List<Quad> {
        val (names, values) = unpackBinding(bindings)
        return runConstruct(names, values, timeoutMillis, maxRows)
    }

    /** Stream CONSTRUCT or DESCRIBE quads. An execution owns its cursor independently of the plan. */
    @JvmOverloads
    public fun streamConstruct(
        bindings: Map<String, Node> = emptyMap(),
        timeoutMillis: Long? = null,
        maxRows: Long? = null,
    ): PreparedRows<Quad> {
        val (names, values) = unpackMap(bindings)
        return graphRows(names, values, timeoutMillis, maxRows, true)
    }

    private fun runConstruct(
        names: List<String>, values: List<Node?>, timeoutMillis: Long?, maxRows: Long?,
    ): List<Quad> = graphRows(names, values, timeoutMillis, maxRows, false).use { it.asSequence().toList() }

    private fun graphRows(
        names: List<String>, values: List<Node?>, timeoutMillis: Long?, maxRows: Long?, auto: Boolean,
    ): PreparedRows<Quad> {
        if (kind != PreparedQueryKind.CONSTRUCT && kind != PreparedQueryKind.DESCRIBE) {
            throw SparklesInvalidException("Invalid", "expected a CONSTRUCT or DESCRIBE prepared query, got $kind")
        }
        val query = bindNative(names, values, timeoutMillis, maxRows)
        return PreparedRows(owner, query, auto) { decoder, cells, base, _ ->
            Quad.create(
                decoder.node(cells[base]) ?: Quad.defaultGraphIRI,
                decoder.node(cells[base + 1])!!,
                decoder.node(cells[base + 2])!!,
                decoder.node(cells[base + 3])!!,
            )
        }
    }

    override fun close() {
        if (closed) return
        closed = true
        plan.close()
    }

}

/**
 * A single-pass result. The consuming thread closes it on exhaustion, error or early exit.
 * [cancel] is also safe from another thread. Native automatic execution may materialize
 * a write transaction or a parameterized query before delivering batches.
 */
public class PreparedRows<T> internal constructor(
    private val owner: DatasetGraphSparkles,
    private val query: FfiQuery,
    private val auto: Boolean,
    private val projection: List<String> = emptyList(),
    private val decode: (RowDecoder, IntArray, Int, IntArray) -> T,
) : Iterator<T>, AutoCloseable {
    private val txn = owner.txn()
    private val decoder = RowDecoder()
    private var batch: io.github.kclejeune.sparkles.jena.internal.RowBatch? = null
    private var row = 0
    private var done = false
    private var closed = false
    @Volatile private var cancelled = false
    private var columns = IntArray(0)

    init {
        owner.handle.preparedQueries.incrementAndGet()
    }

    public fun cancel() {
        cancelled = true
        try {
            query.cancel()
        } catch (_: IllegalStateException) {
            // The consumer already released its handle.
        }
    }

    private fun checkActive() {
        if (cancelled || Thread.currentThread().isInterrupted) throw QueryCancelledException()
        if (txn != null && (!txn.active || owner.txn() !== txn)) {
            throw org.apache.jena.sparql.JenaTransactionException("the transaction of this result has ended or belongs to another thread")
        }
        owner.checkOpen()
    }

    private fun fetch() {
        CancelWatcher.watch(query)
        try {
            val bytes = if (batch == null) {
                val first = ffi { SparklesJni.executeTimed(query, 256, auto) }
                owner.handle.queryTimeNanos.addAndGet(first.nativeNanos.toLong())
                val execution = first.execution
                columns = IntArray(projection.size) { execution.variables.indexOf(projection[it]) }
                done = execution.done
                execution.batch
            } else {
                val next = ffi { SparklesJni.nextBatchTimed(query, 8192) }
                owner.handle.queryTimeNanos.addAndGet(next.nativeNanos)
                done = next.done
                next.batch
            }
            checkActive()
            batch = decoder.decode(bytes)
            row = 0
        } finally {
            CancelWatcher.unwatch(query)
        }
    }

    override fun hasNext(): Boolean {
        if (closed) return false
        try {
            checkActive()
            while (row >= (batch?.rows ?: 0)) {
                if (done) {
                    close()
                    return false
                }
                fetch()
            }
            return true
        } catch (t: Throwable) {
            owner.handle.queryFailures.incrementAndGet()
            owner.handle.queryTimeNanos.addAndGet(query.takeNativeNanos().toLong())
            close()
            throw t
        }
    }

    override fun next(): T {
        if (!hasNext()) throw NoSuchElementException()
        val current = checkNotNull(batch)
        return try {
            decode(decoder, current.cells, row++ * current.columns, columns)
        } catch (t: Throwable) {
            close()
            throw t
        }
    }

    override fun close() {
        if (closed) return
        closed = true
        batch = null
        decoder.clear()
        try {
            if (!done) query.release()
        } finally {
            query.close()
        }
    }
}

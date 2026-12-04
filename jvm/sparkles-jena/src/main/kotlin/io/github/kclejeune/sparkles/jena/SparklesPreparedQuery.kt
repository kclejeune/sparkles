package io.github.kclejeune.sparkles.jena

import io.github.kclejeune.sparkles.jena.engine.BindingSparkles
import io.github.kclejeune.sparkles.jena.internal.RowDecoder
import io.github.kclejeune.sparkles.jena.internal.encodeTerms
import io.github.kclejeune.sparkles.jena.internal.ffi
import io.github.kclejeune.sparkles.jena.internal.ffi.Batch
import io.github.kclejeune.sparkles.jena.internal.ffi.Execution
import io.github.kclejeune.sparkles.jena.internal.ffi.FfiPlan
import io.github.kclejeune.sparkles.jena.internal.ffi.FfiQuery
import io.github.kclejeune.sparkles.jena.internal.ffi.FfiQueryKind
import org.apache.jena.graph.Node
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

    public val variables: List<String> = Collections.unmodifiableList(ffi { plan.variables() })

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

    private fun drainQueryNanos(query: FfiQuery) {
        owner.handle.queryTimeNanos.addAndGet(query.takeNativeNanos().toLong())
    }

    private fun executeInitial(query: FfiQuery, firstRows: UInt): Execution = try {
        ffi { query.executeTimed(firstRows) }.let {
            owner.handle.queryTimeNanos.addAndGet(it.nativeNanos.toLong())
            it.execution
        }
    } catch (t: Throwable) {
        drainQueryNanos(query)
        owner.handle.queryFailures.incrementAndGet()
        throw t
    }

    private fun fetchNext(query: FfiQuery, maxRows: UInt): Batch = try {
        ffi { query.nextBatch(maxRows) }.also {
            drainQueryNanos(query)
        }
    } catch (t: Throwable) {
        drainQueryNanos(query)
        owner.handle.queryFailures.incrementAndGet()
        throw t
    }

    private fun runSelect(
        names: List<String>,
        values: List<Node?>,
        timeoutMillis: Long?,
        maxRows: Long?,
    ): List<Binding> {
        if (kind != PreparedQueryKind.SELECT) {
            throw SparklesInvalidException("Invalid", "expected a SELECT prepared query, got $kind")
        }
        val query = bindNative(names, values, timeoutMillis, maxRows)
        owner.handle.preparedQueries.incrementAndGet()
        try {
            val exec = executeInitial(query, FIRST_ROWS.toUInt())
            val vars = exec.variables.map { Var.alloc(it) }.toTypedArray()
            val decoder = RowDecoder()
            val out = ArrayList<Binding>()
            fun append(raw: ByteArray) {
                val batch = decoder.decode(raw)
                for (r in 0 until batch.rows) {
                    val base = r * batch.columns
                    val rowValues = arrayOfNulls<Node>(vars.size)
                    for (c in vars.indices) {
                        rowValues[c] = decoder.node(batch.cells[base + c])
                    }
                    out.add(BindingSparkles(null, vars, rowValues))
                }
            }
            append(exec.batch)
            var done = exec.done
            while (!done) {
                val next = fetchNext(query, LATER_ROWS.toUInt())
                append(next.batch)
                done = next.done
            }
            return out
        } finally {
            query.release()
            query.close()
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
            return executeInitial(query, 1u).boolean
        } finally {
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

    private fun runConstruct(
        names: List<String>,
        values: List<Node?>,
        timeoutMillis: Long?,
        maxRows: Long?,
    ): List<Quad> {
        if (kind != PreparedQueryKind.CONSTRUCT && kind != PreparedQueryKind.DESCRIBE) {
            throw SparklesInvalidException("Invalid", "expected a CONSTRUCT or DESCRIBE prepared query, got $kind")
        }
        val query = bindNative(names, values, timeoutMillis, maxRows)
        owner.handle.preparedQueries.incrementAndGet()
        try {
            val exec = executeInitial(query, FIRST_ROWS.toUInt())
            val decoder = RowDecoder()
            val out = ArrayList<Quad>()
            fun append(raw: ByteArray) {
                val batch = decoder.decode(raw)
                for (r in 0 until batch.rows) {
                    val base = r * batch.columns
                    val g = decoder.node(batch.cells[base]) ?: Quad.defaultGraphIRI
                    val s = decoder.node(batch.cells[base + 1])!!
                    val p = decoder.node(batch.cells[base + 2])!!
                    val o = decoder.node(batch.cells[base + 3])!!
                    out.add(Quad.create(g, s, p, o))
                }
            }
            append(exec.batch)
            var done = exec.done
            while (!done) {
                val next = fetchNext(query, LATER_ROWS.toUInt())
                append(next.batch)
                done = next.done
            }
            return out
        } finally {
            query.release()
            query.close()
        }
    }

    override fun close() {
        if (closed) return
        closed = true
        plan.close()
    }

    private companion object {
        const val FIRST_ROWS = 256
        const val LATER_ROWS = 8192
    }
}

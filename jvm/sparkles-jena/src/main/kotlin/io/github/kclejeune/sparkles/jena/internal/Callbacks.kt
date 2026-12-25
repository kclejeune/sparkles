package io.github.kclejeune.sparkles.jena.internal

import io.github.kclejeune.sparkles.jena.SparklesAccumulator
import io.github.kclejeune.sparkles.jena.SparklesBatchFunction
import io.github.kclejeune.sparkles.jena.SparklesFunction
import io.github.kclejeune.sparkles.jena.internal.ffi.FfiAggregateFunction
import io.github.kclejeune.sparkles.jena.internal.ffi.FfiCallbackException
import io.github.kclejeune.sparkles.jena.internal.ffi.FfiScalarFunction
import org.apache.jena.graph.Node
import org.apache.jena.query.ARQ
import org.apache.jena.sparql.JenaTransactionException
import org.apache.jena.sparql.engine.binding.BindingFactory
import org.apache.jena.sparql.expr.ExprEvalException
import org.apache.jena.sparql.expr.ExprList
import org.apache.jena.sparql.expr.NodeValue
import org.apache.jena.sparql.function.FunctionEnvBase
import org.apache.jena.sparql.function.FunctionFactory
import org.slf4j.LoggerFactory
import java.util.Collections
import java.util.concurrent.ConcurrentHashMap
import java.util.function.Supplier

/*
 * The Java side of the callbacks of `crates/sparkles-ffi/src/extensions.rs`, which gives
 * the form of the batches.
 */

private val LOG = LoggerFactory.getLogger("io.github.kclejeune.sparkles.jena.SparklesFunctions")

private val EXPRESSION_ERROR = byteArrayOf(Tag.NONE.toByte())
private val NOTHING = ByteArray(0)

/** The argument rows of a batch. */
internal fun decodeArguments(bytes: ByteArray): List<List<Node>> {
    if (bytes.isEmpty()) return emptyList()
    val r = ByteReader(bytes)
    val version = r.u8()
    check(version == ENCODING_VERSION) { "batch encoding $version, expected $ENCODING_VERSION" }
    val rows = r.u32()
    val columns = r.u16()
    return List(rows) { Collections.unmodifiableList(List(columns) { r.term()!! }) }
}

/**
 * The Java functions that run on this thread. A query in a write transaction can call its
 * functions on the thread that has the transaction, whose writes are buffered in Java, so
 * the engine's own check of nested operations would not see a function use it.
 */
internal object CallbackScope {
    private class State(var depth: Int = 0, var refused: Boolean = false)

    private val state = ThreadLocal<State?>()

    /** Whether any function ran, so that programs without functions pay one read. */
    @Volatile
    private var used = false

    /** How many functions this thread is in. */
    fun depth(): Int = if (used) state.get()?.depth ?: 0 else 0

    /** The refusal of a transaction that was open before the running function was called. */
    fun refuse(): JenaTransactionException {
        state.get()?.refused = true
        return JenaTransactionException("a query function cannot use the transaction of its caller")
    }

    /** Run a function's code. A refusal fails the query even if the function hides it. */
    fun <T> run(block: () -> T): T {
        used = true
        val s = state.get() ?: State().also { state.set(it) }
        s.depth++
        try {
            val value = block()
            if (s.refused) throw refuse()
            return value
        } finally {
            if (--s.depth == 0) state.remove()
        }
    }
}

/**
 * Run a callback. The query's error names only the class of an exception, since its message
 * can hold data and `toString` can run any code, and the log has the rest.
 */
private fun guarded(iri: String, block: () -> ByteArray): ByteArray = try {
    CallbackScope.run(block)
} catch (e: Throwable) {
    LOG.debug("<{}> failed", iri, e)
    throw FfiCallbackException.Failed("<$iri> threw ${e.javaClass.name}")
}

/** A function of one solution as a function of a batch. */
internal fun eachRow(function: SparklesFunction): SparklesBatchFunction = SparklesBatchFunction { rows ->
    rows.map { row ->
        try {
            function.call(row)
        } catch (_: ExprEvalException) {
            null
        }
    }
}

internal class ScalarBridge(private val iri: String, private val function: SparklesBatchFunction) : FfiScalarFunction {
    override fun callBatch(rows: ByteArray): ByteArray = guarded(iri) {
        val arguments = decodeArguments(rows)
        val values = function.callBatch(Collections.unmodifiableList(arguments))
        check(values.size == arguments.size) { "${values.size} values for ${arguments.size} rows" }
        encodeTerms(values)
    }
}

internal class AggregateBridge(
    private val iri: String,
    private val factory: Supplier<out SparklesAccumulator>,
) : FfiAggregateFunction {
    /** The open groups of every query that runs, by their process-wide number. */
    private val groups = ConcurrentHashMap<ULong, SparklesAccumulator>()

    override fun accumulate(group: ULong, rows: ByteArray, finish: Boolean): ByteArray = guarded(iri) {
        try {
            val accumulator = groups[group] ?: factory.get().also { groups[group] = it }
            for (row in decodeArguments(rows)) accumulator.add(row)
            if (!finish) {
                NOTHING
            } else {
                val value = accumulator.result()
                release(group)
                if (value == null) EXPRESSION_ERROR else encodeTerms(listOf(value))
            }
        } catch (_: ExprEvalException) {
            release(group)
            EXPRESSION_ERROR
        }
    }

    // The query is failing already, so its own error is the one to report.
    override fun discard(group: ULong) {
        try {
            CallbackScope.run { release(group) }
        } catch (e: Throwable) {
            LOG.debug("closing a group of <{}> failed", iri, e)
        }
    }

    private fun release(group: ULong) {
        groups.remove(group)?.close()
    }
}

/**
 * A function of Jena's registry that declares itself pure. As in ARQ, an instance serves
 * one thread, so each batch makes its own.
 */
internal fun jenaFunction(iri: String, factory: FunctionFactory): SparklesBatchFunction = SparklesBatchFunction { rows ->
    val function = factory.create(iri)
    val binding = BindingFactory.empty()
    val env = FunctionEnvBase(ARQ.getContext())
    var built = -1
    rows.map { row ->
        val arguments = ExprList()
        for (n in row) arguments.add(NodeValue.makeNode(n))
        try {
            if (built != row.size) {
                function.build(iri, arguments, env.context)
                built = row.size
            }
            function.exec(binding, arguments, iri, env)?.asNode()
        } catch (_: ExprEvalException) {
            null
        }
    }
}

package io.github.kclejeune.sparkles.jena

import io.github.kclejeune.sparkles.jena.internal.AggregateBridge
import io.github.kclejeune.sparkles.jena.internal.NativeLoader
import io.github.kclejeune.sparkles.jena.internal.ScalarBridge
import io.github.kclejeune.sparkles.jena.internal.eachRow
import io.github.kclejeune.sparkles.jena.internal.ffi
import io.github.kclejeune.sparkles.jena.internal.ffi.FfiExtensions
import io.github.kclejeune.sparkles.jena.internal.ffi.FfiVolatility
import org.apache.jena.graph.Node
import java.util.Collections
import java.util.function.Supplier

/**
 * A scalar function in Java that Sparkles' engine calls (see [SparklesFunctions]). It may
 * be called from several threads at once, and must not use or close the dataset that the
 * query reads or use a transaction of the thread that runs the query. Either ends the query.
 */
@JvmSuppressWildcards // Java implements it with List<Node>
public fun interface SparklesFunction {
    /**
     * The value for one solution's arguments, which are always bound. `null` and Jena's
     * `ExprEvalException` are SPARQL expression errors. Any other exception ends the query.
     */
    public fun call(arguments: List<Node>): Node?
}

/** A scalar function in Java that takes a batch of solutions in one call. */
@JvmSuppressWildcards // Java implements it with List<Node>
public fun interface SparklesBatchFunction {
    /**
     * The value for each row of arguments, in the order of the rows, where `null` is a
     * SPARQL expression error. An exception, or a list of another size, ends the query.
     */
    public fun callBatch(rows: List<List<Node>>): List<Node?>
}

/**
 * The state of one group of an aggregate in Java. Each group has its own accumulator,
 * which one thread at a time uses. Jena's `ExprEvalException` from any method leaves the
 * group's value unbound, and any other exception ends the query.
 */
@JvmSuppressWildcards // Java implements it with List<Node>
public interface SparklesAccumulator {
    /** Add one solution of the group. The list is empty for an aggregate without arguments. */
    public fun add(arguments: List<Node>)

    /** The group's value, or `null` for none. */
    public fun result(): Node?

    /** Called once when the group ends, also after an error. */
    public fun close() {}
}

/** How much the value of a function may change between calls with the same arguments. */
public enum class SparklesVolatility {
    /** never */
    IMMUTABLE,

    /** between queries, but not during one */
    STABLE,

    /** at any call */
    VOLATILE,
}

/**
 * Marks a Jena function (`org.apache.jena.sparql.function.Function`) or its factory as pure:
 * its value depends only on the values of its arguments, and it has no side effects and
 * does not use the `FunctionEnv` or the binding it is given.
 *
 * A query that calls only such functions of Jena's `FunctionRegistry` runs in Sparkles'
 * engine, which calls them with batches of solutions. A query that calls any other
 * function that only Jena knows runs in ARQ.
 */
public interface SparklesPureFunction

/**
 * Functions and aggregates in Java that Sparkles' engine calls while it runs a query,
 * immutable once built. [SparklesOptions.functions] gives them to every query on a dataset,
 * and the context symbol [Sparkles.FUNCTIONS] to one query in place of the dataset's.
 *
 * The engine hands a function up to 1024 solutions per crossing into Java where every
 * solution reaches the call, and single solutions elsewhere, such as in an arm of `IF`. A
 * query calls a function as `<iri>(…)` and an aggregate as `AGG <iri>(…)`, in ARQ syntax. ARQ
 * does not know these functions, so a query that needs ARQ and calls one is refused.
 * The values of one crossing may take at most 1 MiB together, and more ends the query.
 *
 * The native library holds the functions as long as this object or a query that uses it is
 * reachable. A function that refers back to this object, or to a dataset whose options
 * have it, is therefore never collected.
 */
public class SparklesFunctions private constructor(b: Builder) {
    internal val entries: List<Entry> = b.entries.values.toList()

    /** The IRIs of the scalar functions. */
    public val functions: Set<String> = iris<Entry.Scalar>()

    /** The IRIs of the aggregates. */
    public val aggregates: Set<String> = iris<Entry.Aggregate>()

    internal val native: FfiExtensions = install(entries)

    private inline fun <reified T : Entry> iris(): Set<String> =
        Collections.unmodifiableSet(entries.filterIsInstance<T>().mapTo(LinkedHashSet()) { it.iri })

    override fun toString(): String = "SparklesFunctions(functions=$functions, aggregates=$aggregates)"

    internal sealed class Entry {
        abstract val iri: String
        abstract fun addTo(extensions: FfiExtensions)

        class Scalar(
            override val iri: String,
            private val minArity: Int,
            private val maxArity: Int,
            private val volatility: SparklesVolatility,
            private val function: SparklesBatchFunction,
        ) : Entry() {
            override fun addTo(extensions: FfiExtensions) = extensions.addScalar(
                iri, minArity.toUInt(), maxArity.toUInt(), volatility.native(), ScalarBridge(iri, function),
            )
        }

        class Aggregate(
            override val iri: String,
            private val arity: Int,
            private val volatility: SparklesVolatility,
            private val factory: Supplier<out SparklesAccumulator>,
        ) : Entry() {
            override fun addTo(extensions: FfiExtensions) = extensions.addAggregate(
                iri, arity.toUInt(), volatility.native(), AggregateBridge(iri, factory),
            )
        }
    }

    /** Builds [SparklesFunctions]. */
    public class Builder internal constructor() {
        internal val entries = LinkedHashMap<String, Entry>()

        /** Register a volatile function that takes `arity` arguments. */
        public fun function(iri: String, arity: Int, function: SparklesFunction): Builder =
            function(iri, arity, arity, SparklesVolatility.VOLATILE, function)

        /** Register a function that takes from `minArity` to `maxArity` arguments, at most 128. */
        public fun function(
            iri: String,
            minArity: Int,
            maxArity: Int,
            volatility: SparklesVolatility,
            function: SparklesFunction,
        ): Builder = batchFunction(iri, minArity, maxArity, volatility, eachRow(function))

        /** Register a function that takes batches of solutions. */
        public fun batchFunction(
            iri: String,
            minArity: Int,
            maxArity: Int,
            volatility: SparklesVolatility,
            function: SparklesBatchFunction,
        ): Builder {
            require(minArity in 0..maxArity && maxArity <= MAX_ARITY) { "a function takes 0 to $MAX_ARITY arguments, not $minArity to $maxArity" }
            return add(Entry.Scalar(iri, minArity, maxArity, volatility, function))
        }

        /** Register a volatile aggregate that takes `arity` arguments. */
        public fun aggregate(iri: String, arity: Int, factory: Supplier<out SparklesAccumulator>): Builder =
            aggregate(iri, arity, SparklesVolatility.VOLATILE, factory)

        /**
         * Register an aggregate that takes `arity` arguments, from 0 to 128. The factory
         * makes the accumulator of each group.
         */
        public fun aggregate(
            iri: String,
            arity: Int,
            volatility: SparklesVolatility,
            factory: Supplier<out SparklesAccumulator>,
        ): Builder {
            require(arity in 0..MAX_ARITY) { "an aggregate takes 0 to $MAX_ARITY arguments, not $arity" }
            return add(Entry.Aggregate(iri, arity, volatility, factory))
        }

        private fun add(entry: Entry): Builder = apply {
            require(entries.putIfAbsent(entry.iri, entry) == null) { "<${entry.iri}> is registered twice" }
        }

        /**
         * The functions registered so far. It throws [SparklesInvalidException] for an IRI
         * that is not absolute or that names a function of Sparkles' own.
         */
        public fun build(): SparklesFunctions = SparklesFunctions(this)
    }

    public companion object {
        internal const val MAX_ARITY = 128

        @JvmStatic
        public fun builder(): Builder = Builder()

        internal fun install(entries: List<Entry>): FfiExtensions {
            NativeLoader.load()
            val extensions = ffi { FfiExtensions() }
            try {
                for (e in entries) ffi { e.addTo(extensions) }
            } catch (e: Throwable) {
                extensions.close()
                throw e
            }
            return extensions
        }
    }
}

private fun SparklesVolatility.native(): FfiVolatility = when (this) {
    SparklesVolatility.IMMUTABLE -> FfiVolatility.IMMUTABLE
    SparklesVolatility.STABLE -> FfiVolatility.STABLE
    SparklesVolatility.VOLATILE -> FfiVolatility.VOLATILE
}

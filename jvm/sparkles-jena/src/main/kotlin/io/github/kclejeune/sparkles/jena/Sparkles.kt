package io.github.kclejeune.sparkles.jena

import io.github.kclejeune.sparkles.jena.engine.QueryEngineSparkles
import io.github.kclejeune.sparkles.jena.engine.UpdateEngineSparkles
import io.github.kclejeune.sparkles.jena.internal.NativeLoader
import io.github.kclejeune.sparkles.jena.internal.ffi
import io.github.kclejeune.sparkles.jena.internal.ffi.buildInfo as nativeBuildInfo
import org.apache.jena.atlas.json.JsonObject
import org.apache.jena.sparql.util.Symbol
import org.apache.jena.sys.JenaSubsystemLifecycle
import org.apache.jena.sys.JenaSystem

/** Context symbols that Sparkles reads (P04 §3.8), and start-up. */
public object Sparkles {
    private const val NS = "urn:x-sparkles:symbol#"

    /** A point-in-time reference: head, commit:N, time:ISO8601 or snapshot:NAME. */
    @JvmField
    public val AT: Symbol = Symbol.create(NS + "at")

    /** Queries see the union of the named graphs as their default graph (a Boolean). */
    @JvmField
    public val UNION_DEFAULT_GRAPH: Symbol = Symbol.create(NS + "unionDefaultGraph")

    /** True adds materialized inferences, false reads asserted data alone and omission inherits the dataset setting. */
    @JvmField
    public val INCLUDE_INFERRED: Symbol = Symbol.create(NS + "includeInferred")

    /** Sparse [InferenceOverrides] for a query. */
    @JvmField
    public val INFERENCE: Symbol = Symbol.create(NS + "inference")

    /** The most rows of an intermediate result (a number). */
    @JvmField
    public val MAX_ROWS: Symbol = Symbol.create(NS + "maxRows")

    /** The most estimated bytes of intermediate results alive at once (a number). */
    @JvmField
    public val MAX_MEMORY_BYTES: Symbol = Symbol.create(NS + "maxMemoryBytes")

    /** The most rows all operators of a request produce together (a number). */
    @JvmField
    public val MAX_ROWS_PRODUCED: Symbol = Symbol.create(NS + "maxRowsProduced")

    /**
     * How Sparkles runs a query (a Boolean). Unset is automatic execution, which streams
     * the plans that measured faster as cursors and runs the others eagerly. True streams
     * every SELECT through a cursor, and false runs every query eagerly.
     */
    @JvmField
    public val STREAMING_EXECUTION: Symbol = Symbol.create(NS + "streamingExecution")

    /** Reject plans that require full materialization in streaming mode (Boolean). */
    @JvmField
    public val STREAMING_STRICT: Symbol = Symbol.create(NS + "streamingStrict")

    /**
     * How the query's aggregates treat errors: an [AggregateErrors] or its name, over the
     * dataset's setting. ARQ reads errors as Jena does, so under another reading a query
     * with MIN, MAX, AVG or GROUP_CONCAT that would fall back to ARQ fails instead, unless
     * the fallback mode is ALWAYS.
     */
    @JvmField
    public val AGGREGATE_ERRORS: Symbol = Symbol.create(NS + "aggregateErrors")

    /** Neither read nor write Sparkles' result cache (a Boolean), as for benchmarks. */
    @JvmField
    public val NO_CACHE: Symbol = Symbol.create(NS + "noCache")

    /**
     * The most `find` calls a small query may be estimated to make and still run in ARQ
     * over `find()` rather than in Sparkles' engine (a number, where 0 runs every query in
     * Sparkles). The default is the system property `sparkles.smallQueries`, else 32.
     */
    @JvmField
    public val SMALL_QUERY_FINDS: Symbol = Symbol.create(NS + "smallQueryFinds")

    /** The Java functions of one query, a [SparklesFunctions] in place of the dataset's. */
    @JvmField
    public val FUNCTIONS: Symbol = Symbol.create(NS + "functions")

    /** The fallback mode of one query: a [SparklesFallback] or its name. */
    @JvmField
    public val FALLBACK: Symbol = Symbol.create(NS + "fallback")

    /** Why this execution chose ARQ, available on the execution context after planning. */
    @JvmField
    public val FALLBACK_REASON: Symbol = Symbol.create(NS + "fallbackReason")

    internal val RESOLVED_AT: Symbol = Symbol.create(NS + "resolvedAt")

    /** The version of this library. */
    @JvmStatic
    public fun version(): String = NativeLoader.version

    /**
     * The build of the native library: `version`, `commit`, `target`, `profile`, `features`,
     * `allocator`, `availableParallelism` and `formats`, as `sparkles version --format json`
     * reports them for the server. `commit` is `unknown` in a build without Git metadata.
     * The call loads the native library.
     */
    @JvmStatic
    public fun buildInfo(): JsonObject {
        NativeLoader.load()
        return document(ffi { nativeBuildInfo() }).asObject
    }

    /**
     * Initialize Jena and load the native library now, so that a missing or mismatched
     * library fails at start-up rather than at the first open.
     */
    @JvmStatic
    public fun init() {
        JenaSystem.init()
        NativeLoader.load()
    }
}

/**
 * Registers the query and update engines with Jena when Jena initializes (listed in
 * `META-INF/services/org.apache.jena.sys.JenaSubsystemLifecycle`). The native library is
 * loaded by the first dataset opened, not here.
 */
public class InitSparkles : JenaSubsystemLifecycle {
    override fun start() {
        io.github.kclejeune.sparkles.jena.engine.FallbackDetector.initialize()
        io.github.kclejeune.sparkles.jena.assembler.VocabSparkles.register()
        io.github.kclejeune.sparkles.jena.engine.DescribeSparkles.register()
        QueryEngineSparkles.register()
        UpdateEngineSparkles.register()
    }

    override fun stop() {}

    /** After ARQ and TDB2. */
    override fun level(): Int = 60
}
